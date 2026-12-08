//! `statistics export`: a Project's Export, written to files from where the last run stopped.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::mem;
use std::path::Path;
use std::time::SystemTime;

use percent_encoding::utf8_percent_encode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use ureq::http::Method;

use crate::config;
use crate::failure::Failure;
use crate::http::Client;
use crate::output;
use crate::request::UNRESERVED;
use crate::response;

/// The kinds of record an Export has, in the order a run reads them.
const KINDS: [&str; 7] = [
    "requests",
    "page-views",
    "conversions",
    "app-activity",
    "track-events",
    "app-users",
    "customers",
];
const STATE_FILE: &str = "statistics-export.json";
/// A kind's file while it is written. One found at the start of a run was left by a run that was killed.
const PARTIAL_EXTENSION: &str = "ndjson.partial";

/// What the state file holds: whose Export the folder is, and the last cursor of each kind.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    host: String,
    project_id: u64,
    cursors: BTreeMap<String, String>,
}

/// Lines read from the Export: how many, and the cursor of the last one.
struct Lines {
    records: u64,
    cursor: String,
}

/// `statistics export <project-id> --out <folder>`. A kind's cursor is saved only after its file is complete, so a
/// run that stops part-way repeats records next time and never skips any.
pub fn run(project_id: u64, folder: &Path) -> Result<(), Failure> {
    let run_at = utc_instant(SystemTime::now());
    let stamp = run_at.replace(['-', ':'], "");
    let state_path = folder.join(STATE_FILE);
    let mut state = load_state(&state_path, config::host(), project_id)?;
    let mut client = Client::signed_in()?;
    fs::create_dir_all(folder).map_err(|error| Failure::file(folder, error))?;
    remove_partials(folder)?;

    let mut kinds = Map::new();
    for kind in KINDS {
        let name = format!("{kind}-{stamp}.ndjson");
        let summary = match export_kind(&mut client, &state, kind, &folder.join(&name))? {
            Some(lines) => {
                state.cursors.insert(kind.to_string(), lines.cursor);
                save_state(&state_path, &state)?;
                json!({ "records": lines.records, "file": name })
            }
            None => json!({ "records": 0, "file": null }),
        };
        kinds.insert(kind.to_string(), summary);
    }
    output::print_json(&json!({ "projectId": project_id, "runAt": run_at, "kinds": kinds }));
    Ok(())
}

/// `moment` in UTC to the second, such as `2026-11-16T03:00:00Z`.
fn utc_instant(moment: SystemTime) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // An HTTP date is UTC at a fixed width: `Mon, 16 Nov 2026 03:00:00 GMT`.
    let date = httpdate::fmt_http_date(moment);
    let month = 1 + MONTHS
        .iter()
        .position(|name| *name == &date[8..11])
        .expect("an HTTP date names its month");
    format!(
        "{}-{month:02}-{}T{}Z",
        &date[12..16],
        &date[5..7],
        &date[17..25]
    )
}

/// The folder's state, or a new one when it has none. A folder of another Project or host is refused.
fn load_state(path: &Path, host: String, project_id: u64) -> Result<State, Failure> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(State {
                host,
                project_id,
                cursors: BTreeMap::new(),
            });
        }
        Err(error) => return Err(Failure::file(path, error)),
    };
    let state: State = serde_json::from_slice(&bytes).map_err(|error| {
        Failure::Usage(format!(
            "{} does not parse as an Export state file: {error}",
            path.display()
        ))
    })?;
    if state.host != host || state.project_id != project_id {
        return Err(Failure::Usage(format!(
            "{} says this folder belongs to Project {} on {}, not Project {project_id} on {host}. Give --out another folder.",
            path.display(),
            state.project_id,
            state.host
        )));
    }
    Ok(state)
}

/// Writes a temporary file, then renames it over the old one, so a crash never leaves half a state file.
fn save_state(path: &Path, state: &State) -> Result<(), Failure> {
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(state).expect("the state always serializes");
    let written = File::create(&temporary)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path));
    written.map_err(|error| {
        // Ignored: the temporary file may not exist, and the write error is the one to report.
        let _ = fs::remove_file(&temporary);
        Failure::file(path, error)
    })
}

fn remove_partials(folder: &Path) -> Result<(), Failure> {
    let failed = |error| Failure::file(folder, error);
    let suffix = format!(".{PARTIAL_EXTENSION}");
    for entry in fs::read_dir(folder).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        if path.to_string_lossy().ends_with(&suffix) {
            fs::remove_file(&path).map_err(|error| Failure::file(&path, error))?;
        }
    }
    Ok(())
}

/// Reads one kind from its saved cursor into `file`. `None`, and no file, when nothing is new; a failure leaves no
/// file either.
fn export_kind(
    client: &mut Client,
    state: &State,
    kind: &str,
    file: &Path,
) -> Result<Option<Lines>, Failure> {
    let partial = file.with_extension(PARTIAL_EXTENSION);
    let opened = File::create_new(&partial).map_err(|error| Failure::file(&partial, error))?;
    let result = read_pages(client, state, kind, opened, &partial).and_then(|lines| {
        if lines.is_some() {
            publish(&partial, file)?;
        }
        Ok(lines)
    });
    if !matches!(result, Ok(Some(_))) {
        // Ignored: the failure that led here is the one to report, and the next run removes a leftover.
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Calls one kind's Export until it answers an empty page, writing every line to `file` and syncing it to disk.
fn read_pages(
    client: &mut Client,
    state: &State,
    kind: &str,
    file: File,
    path: &Path,
) -> Result<Option<Lines>, Failure> {
    let mut file = BufWriter::new(file);
    let export = format!("/api/v1/projects/{}/exports/{kind}", state.project_id);
    let mut read: Option<Lines> = None;
    loop {
        let after = read
            .as_ref()
            .map(|lines| &lines.cursor)
            .or_else(|| state.cursors.get(kind));
        let url = match after {
            Some(cursor) => format!("{export}?after={}", utf8_percent_encode(cursor, UNRESERVED)),
            None => export.clone(),
        };
        let page = response::success_body(client.send(&Method::GET, &url, None)?)?;
        let Some(mut lines) = copy_page(page, &mut file, path)? else {
            break;
        };
        lines.records += read.map_or(0, |earlier| earlier.records);
        read = Some(lines);
    }
    file.flush()
        .and_then(|()| file.get_ref().sync_all())
        .map_err(|error| Failure::file(path, error))?;
    Ok(read)
}

/// Copies one page into `file` as it arrives, one line in memory at a time. `None` for the empty page that ends a
/// kind.
fn copy_page(
    page: impl Read,
    file: &mut impl Write,
    path: &Path,
) -> Result<Option<Lines>, Failure> {
    let mut page = BufReader::new(page);
    let mut line = Vec::new();
    let mut last = Vec::new();
    let mut records = 0;
    while page
        .read_until(b'\n', &mut line)
        .map_err(response::network)?
        > 0
    {
        file.write_all(&line)
            .map_err(|error| Failure::file(path, error))?;
        records += 1;
        mem::swap(&mut line, &mut last);
        line.clear();
    }
    if records == 0 {
        return Ok(None);
    }
    let cursor = cursor_of(&last)?;
    Ok(Some(Lines { records, cursor }))
}

/// The cursor of a page's last line, which must be whole.
fn cursor_of(line: &[u8]) -> Result<String, Failure> {
    #[derive(Deserialize)]
    struct Line {
        cursor: String,
    }
    line.strip_suffix(b"\n")
        .and_then(|line| serde_json::from_slice::<Line>(line).ok())
        .map(|line| line.cursor)
        .ok_or_else(|| {
            Failure::invalid_response(
                "The Export page does not end in a line of JSON with a string `cursor` and a line feed.",
            )
        })
}

/// Gives a complete file its name, never replacing the file of another run that started in the same second.
fn publish(partial: &Path, file: &Path) -> Result<(), Failure> {
    let failed = |error| Failure::file(file, error);
    if file.try_exists().map_err(failed)? {
        return Err(failed(io::ErrorKind::AlreadyExists.into()));
    }
    fs::rename(partial, file).map_err(failed)
}
