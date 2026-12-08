mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use support::{FakeServer, Reply, Run, statistics_with_token, unix_now};

const BASE: &str = "/api/v1/projects/12/exports/";

fn ndjson(body: &[u8]) -> Reply {
    Reply::with_type(200, "application/x-ndjson", body)
}

fn gzipped(body: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(body).unwrap();
    encoder.finish().unwrap()
}

/// A Fake host holding `pages` of Project 12, each as `<kind>[?after=…]` and its body; any other read is empty.
fn host_with(pages: &'static [(&'static str, &'static str)]) -> FakeServer {
    FakeServer::start(move |request| {
        let read = request.url.strip_prefix(BASE).expect("an Export read");
        let page = pages.iter().find(|(key, _)| *key == read);
        ndjson(page.map_or("", |(_, body)| body).as_bytes())
    })
}

fn export(server: &FakeServer, folder: &Path) -> Run {
    statistics_with_token(server, &["export", "12", "--out", folder.to_str().unwrap()])
}

/// The Export reads that reached the Fake host, without the path they share.
fn reads(server: &FakeServer) -> Vec<String> {
    server
        .requests()
        .iter()
        .map(|request| request.url.strip_prefix(BASE).unwrap().to_string())
        .collect()
}

/// Every file in `folder` with its content.
fn files(folder: &Path) -> BTreeMap<String, String> {
    fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                fs::read_to_string(entry.path()).unwrap(),
            )
        })
        .collect()
}

fn names(folder: &Path) -> Vec<String> {
    files(folder).into_keys().collect()
}

fn state(folder: &Path) -> Value {
    serde_json::from_slice(&fs::read(folder.join("statistics-export.json")).unwrap()).unwrap()
}

fn write_state(folder: &Path, host: &str, cursors: Value) {
    let state = json!({ "host": host, "projectId": 12, "cursors": cursors });
    fs::write(folder.join("statistics-export.json"), state.to_string()).unwrap();
}

/// The run time of a summary's `runAt`, as file names write it.
fn stamp(run: &Run) -> String {
    run.stdout_json()["runAt"]
        .as_str()
        .unwrap()
        .replace(['-', ':'], "")
}

/// Unix seconds of a UTC instant such as `2026-11-16T03:00:00Z`.
fn unix_seconds(instant: &str) -> u64 {
    assert_eq!(instant.len(), 20, "{instant}");
    assert!(instant.ends_with('Z'), "{instant}");
    let number = |from: usize, to: usize| instant[from..to].parse::<u64>().unwrap();
    let (month, day) = (number(5, 7), number(8, 10));
    // Days since 1970-01-01, counting years from March so that the leap day comes last.
    let year = number(0, 4) - u64::from(month <= 2);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = year * 365 + year / 4 - year / 100 + year / 400 + day_of_year - 719_468;
    days * 86_400 + number(11, 13) * 3_600 + number(14, 16) * 60 + number(17, 19)
}

#[test]
fn a_first_run_backfills_into_new_files_and_the_next_run_resumes_from_their_cursors() {
    let server = host_with(&[
        (
            "requests",
            "{\"cursor\":\"1\",\"url\":\"https://shop.test/a\"}\n{\"cursor\":\"2\", \"processingTimeMs\":1.50}\n",
        ),
        (
            "requests?after=2",
            "{\"cursor\":\"3\",\"userName\":\"Zo\\u00eb\"}\n",
        ),
        ("app-users", "{\"cursor\":\"c 7&\",\"name\":\"Zoë\"}\n"),
    ]);
    let parent = tempfile::tempdir().unwrap();
    let folder = parent.path().join("data/statistics");

    let before = unix_now();
    let first = export(&server, &folder);
    let after = unix_now();

    assert_eq!(first.code, 0, "{first:#?}");
    let run_at = first.stdout_json()["runAt"].as_str().unwrap().to_string();
    assert!(
        (before..=after).contains(&unix_seconds(&run_at)),
        "{run_at}"
    );
    let stamp = stamp(&first);
    let requests_file = format!("requests-{stamp}.ndjson");
    let app_users_file = format!("app-users-{stamp}.ndjson");
    assert_eq!(
        first.stdout,
        format!(
            "{{\"projectId\":12,\"runAt\":\"{run_at}\",\"kinds\":{{\
             \"requests\":{{\"records\":3,\"file\":\"{requests_file}\"}},\
             \"page-views\":{{\"records\":0,\"file\":null}},\
             \"conversions\":{{\"records\":0,\"file\":null}},\
             \"app-activity\":{{\"records\":0,\"file\":null}},\
             \"track-events\":{{\"records\":0,\"file\":null}},\
             \"app-users\":{{\"records\":1,\"file\":\"{app_users_file}\"}},\
             \"customers\":{{\"records\":0,\"file\":null}}}}}}\n"
        )
    );
    assert_eq!(
        names(&folder),
        [
            app_users_file.as_str(),
            requests_file.as_str(),
            "statistics-export.json"
        ]
    );
    assert_eq!(
        files(&folder)[&requests_file],
        "{\"cursor\":\"1\",\"url\":\"https://shop.test/a\"}\n{\"cursor\":\"2\", \"processingTimeMs\":1.50}\n\
         {\"cursor\":\"3\",\"userName\":\"Zo\\u00eb\"}\n"
    );
    assert_eq!(
        files(&folder)[&app_users_file],
        "{\"cursor\":\"c 7&\",\"name\":\"Zoë\"}\n"
    );
    assert_eq!(
        reads(&server),
        [
            "requests",
            "requests?after=2",
            "requests?after=3",
            "page-views",
            "conversions",
            "app-activity",
            "track-events",
            "app-users",
            "app-users?after=c%207%26",
            "customers",
        ]
    );
    assert_eq!(
        state(&folder),
        json!({
            "host": server.url(),
            "projectId": 12,
            "cursors": { "requests": "3", "app-users": "c 7&" },
        })
    );

    // A killed run left half a file behind.
    fs::write(
        folder.join("customers-20260101T000000Z.ndjson.partial"),
        "{\"cur",
    )
    .unwrap();
    let kept = files(&folder);

    let second = export(&server, &folder);

    assert_eq!(second.code, 0, "{second:#?}");
    for (kind, summary) in second.stdout_json()["kinds"].as_object().unwrap() {
        assert_eq!(*summary, json!({ "records": 0, "file": null }), "{kind}");
    }
    assert_eq!(
        reads(&server)[10..],
        [
            "requests?after=3",
            "page-views",
            "conversions",
            "app-activity",
            "track-events",
            "app-users?after=c%207%26",
            "customers",
        ]
    );
    let mut expected = kept;
    expected.remove("customers-20260101T000000Z.ndjson.partial");
    assert_eq!(files(&folder), expected);
}

#[test]
fn a_failed_call_keeps_the_finished_kinds_and_drops_the_unfinished_one() {
    const PROBLEM: &str = "{\"title\":\"The License has ended.\",\"status\":403}";
    let server = FakeServer::start(|request| match &request.url[BASE.len()..] {
        "requests" => ndjson(b"{\"cursor\":\"1\"}\n"),
        "page-views" => ndjson(b"{\"cursor\":\"2\"}\n"),
        "conversions?after=40" => ndjson(b"{\"cursor\":\"41\"}\n"),
        "conversions?after=41" => Reply::problem(403, PROBLEM),
        _ => ndjson(b""),
    });
    let folder = tempfile::tempdir().unwrap();
    write_state(folder.path(), &server.url(), json!({ "conversions": "40" }));

    let run = export(&server, folder.path());

    assert_eq!(run.code, 1, "{run:#?}");
    assert_eq!(run.stderr, format!("{PROBLEM}\n"));
    assert_eq!(run.stdout, "");
    assert_eq!(reads(&server).last().unwrap(), "conversions?after=41");
    let names = names(folder.path());
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names[0].starts_with("page-views-") && names[0].ends_with("Z.ndjson"));
    assert!(names[1].starts_with("requests-") && names[1].ends_with("Z.ndjson"));
    assert_eq!(names[2], "statistics-export.json");
    assert_eq!(
        state(folder.path())["cursors"],
        json!({ "requests": "1", "page-views": "2", "conversions": "40" })
    );
}

#[test]
fn a_page_that_is_not_a_whole_export_page_leaves_no_file_or_cursor() {
    const NOT_A_PAGE: &str =
        "The Export page does not end in a line of JSON with a string `cursor` and a line feed.";
    let cut_off = {
        let mut body = gzipped(b"{\"cursor\":\"1\"}\n");
        body.truncate(body.len() - 12);
        body
    };
    let cases: [(&str, Vec<u8>, bool, &str); 4] = [
        (
            "no final line feed",
            b"{\"cursor\":\"1\"}\n{\"cursor\":\"2\"}".to_vec(),
            false,
            "invalid-response",
        ),
        (
            "last line not JSON",
            b"{\"cursor\":\"1\"}\n<html>\n".to_vec(),
            false,
            "invalid-response",
        ),
        (
            "cursor not a string",
            b"{\"cursor\":1}\n".to_vec(),
            false,
            "invalid-response",
        ),
        ("body broke off", cut_off, true, "network"),
    ];
    for (name, body, gzip, error) in cases {
        let server = FakeServer::start(move |_| {
            let reply = ndjson(&body);
            if gzip {
                reply.header("Content-Encoding", "gzip")
            } else {
                reply
            }
        });
        let folder = tempfile::tempdir().unwrap();

        let run = export(&server, folder.path());

        assert_eq!(run.code, 1, "{name}: {run:#?}");
        assert_eq!(run.stderr_json()["error"], error, "{name}: {run:#?}");
        if error == "invalid-response" {
            assert_eq!(run.stderr_json()["message"], NOT_A_PAGE, "{name}");
        }
        assert_eq!(names(folder.path()), [""; 0], "{name}");
    }
}

#[test]
fn a_gzipped_answer_is_written_unzipped() {
    let server = FakeServer::start(|request| {
        if request.url.ends_with("/requests") {
            ndjson(&gzipped(b"{\"cursor\":\"1\"}\n{\"cursor\":\"2\"}\n"))
                .header("Content-Encoding", "gzip")
        } else {
            ndjson(b"")
        }
    });
    let folder = tempfile::tempdir().unwrap();

    let run = export(&server, folder.path());

    assert_eq!(run.code, 0, "{run:#?}");
    assert_eq!(
        files(folder.path())[&format!("requests-{}.ndjson", stamp(&run))],
        "{\"cursor\":\"1\"}\n{\"cursor\":\"2\"}\n"
    );
}

/// Bodies a Statistics Development host answered on `exports/requests` and `exports/app-users`.
#[test]
fn a_real_export_answer_is_written_as_it_came() {
    const REQUESTS: &str = r#"{"cursor":"18086","timestamp":"2026-01-15T09:00:00Z","url":"https://verify.example/checkout","userId":"verify-user-1","userName":"Verify User 1","customerId":null,"processingTimeMs":250,"tags":{"type":"web","environment":"verify"}}
{"cursor":"18087","timestamp":"2026-01-15T09:05:00Z","url":"https://verify.example/checkout?step=2","userId":"verify-user-1","userName":"Verify User 1","customerId":null,"processingTimeMs":400,"tags":{"type":"web","environment":"verify"}}
{"cursor":"18088","timestamp":"2026-01-15T10:00:00Z","url":"https://verify.example/cart","userId":"verify-user-2","userName":null,"customerId":null,"processingTimeMs":120,"tags":{"type":"web","environment":"verify"}}
{"cursor":"18089","timestamp":"2025-03-01T08:00:00Z","url":"https://verify.example/late","userId":"verify-user-2","userName":null,"customerId":null,"processingTimeMs":120,"tags":{}}
"#;
    const APP_USERS: &str = r#"{"cursor":"13","userId":"u-1","name":"Zo\u00EB Jansen","fields":[{"name":"seats","type":"number","value":3}]}
"#;
    let server = FakeServer::start(|request| match &request.url[BASE.len()..] {
        "requests" => ndjson(REQUESTS.as_bytes()),
        "app-users" => ndjson(APP_USERS.as_bytes()),
        _ => ndjson(b""),
    });
    let folder = tempfile::tempdir().unwrap();

    let run = export(&server, folder.path());

    assert_eq!(run.code, 0, "{run:#?}");
    let stamp = stamp(&run);
    let written = files(folder.path());
    assert_eq!(written[&format!("requests-{stamp}.ndjson")], REQUESTS);
    assert_eq!(written[&format!("app-users-{stamp}.ndjson")], APP_USERS);
}

#[test]
fn a_folder_of_another_export_is_refused_before_any_call() {
    let server = FakeServer::start(|_| Reply::empty(500));
    let url = server.url();
    let cases = [
        (
            json!({ "host": "https://other.test", "projectId": 12, "cursors": {} }).to_string(),
            format!(
                "says this folder belongs to Project 12 on https://other.test, not Project 12 on {url}."
            ),
        ),
        (
            json!({ "host": url, "projectId": 7, "cursors": {} }).to_string(),
            format!("says this folder belongs to Project 7 on {url}, not Project 12 on {url}."),
        ),
        (
            "not JSON".to_string(),
            "does not parse as an Export state file".to_string(),
        ),
        (
            json!({ "host": url, "projectId": 12 }).to_string(),
            "does not parse as an Export state file: missing field `cursors`".to_string(),
        ),
    ];
    for (content, message) in cases {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("statistics-export.json"), &content).unwrap();
        fs::write(folder.path().join("requests-x.ndjson.partial"), "{").unwrap();
        let before = files(folder.path());

        let run = export(&server, folder.path());

        assert_eq!(run.code, 2, "{content}: {run:#?}");
        let error = run.stderr_json();
        assert_eq!(error["error"], "usage", "{content}");
        let said = error["message"].as_str().unwrap();
        let state_file = folder.path().join("statistics-export.json");
        assert!(
            said.starts_with(&format!("{} {message}", state_file.display())),
            "{said}"
        );
        assert_eq!(files(folder.path()), before, "{content}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn a_state_file_that_cannot_be_read_is_a_file_error() {
    let server = FakeServer::start(|_| Reply::empty(500));
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir(folder.path().join("statistics-export.json")).unwrap();

    let run = export(&server, folder.path());

    assert_eq!(run.code, 1, "{run:#?}");
    assert_eq!(run.stderr_json()["error"], "file");
    assert!(server.requests().is_empty());
}

#[test]
fn a_state_file_that_cannot_be_saved_keeps_the_complete_file() {
    let folder = tempfile::tempdir().unwrap();
    let state_file = folder.path().join("statistics-export.json");
    // The state file's place is taken while the run reads, so saving it fails.
    let server = FakeServer::start(move |request| {
        if request.url.ends_with("/requests") {
            fs::create_dir(&state_file).unwrap();
            ndjson(b"{\"cursor\":\"1\"}\n")
        } else {
            ndjson(b"")
        }
    });

    let run = export(&server, folder.path());

    assert_eq!(run.code, 1, "{run:#?}");
    assert_eq!(run.stderr_json()["error"], "file");
    assert_eq!(reads(&server), ["requests", "requests?after=1"]);
    let mut names: Vec<String> = fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names[0].starts_with("requests-") && names[0].ends_with("Z.ndjson"));
    assert_eq!(names[1], "statistics-export.json");
}
