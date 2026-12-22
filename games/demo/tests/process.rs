// SPDX-License-Identifier: AGPL-3.0-or-later
use bbsbox_game_host::{
    Manifest,
    protocol::{Action, Operation, Reason, ResultBody, State},
    sessions::PlayerId,
    worker::Worker,
};
use bbsbox_maintenance::{
    Limits,
    checkpoints::{Registration, WorkerCheckpoint, with_checkpoints},
};
use std::{path::Path, time::Duration};

fn player(id: u8) -> PlayerId {
    serde_json::from_value(serde_json::to_value([id; 16]).unwrap()).unwrap()
}

fn read(body: ResultBody) -> State {
    match body {
        ResultBody::State { state } => state,
        other => panic!("expected game state, received {other:?}"),
    }
}

fn you<'a>(state: &'a State, field: &str) -> &'a serde_json::Value {
    &state["you"][field]
}

fn act(player: PlayerId, command: u8, verb: &str, arg: Option<&str>) -> Operation {
    Operation::Act {
        player,
        command: [command; 16],
        action: Action::new(verb, arg),
    }
}

fn refusal(body: ResultBody) -> (Reason, Option<String>) {
    match body {
        ResultBody::Refused { reason, detail } => (reason, detail),
        other => panic!("expected a refusal, received {other:?}"),
    }
}

fn launch(state: &Path) -> Worker {
    let manifest = Manifest::parse(include_bytes!("../manifest.json")).unwrap();
    let executable = Path::new(env!("CARGO_BIN_EXE_bbsbox-demo-worker"));
    Worker::launch(executable, state, &manifest, Duration::from_secs(4)).unwrap()
}

#[test]
fn actual_worker_process_keeps_characters_and_deduplicates_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("game.sqlite");
    let mut worker = launch(&state);
    let first = player(1);
    let second = player(2);
    let outside = player(3);
    let joined = read(worker.call(Operation::Join { player: first }).unwrap());
    assert_eq!(you(&joined, "place"), "town");
    assert_eq!(you(&joined, "level"), 1);
    assert_eq!(joined["delvers"], 1);
    assert!(
        joined["summary"]
            .as_str()
            .unwrap()
            .contains("level 1 delver")
    );
    // Joining again keeps the same delver.
    assert_eq!(
        read(worker.call(Operation::Join { player: first }).unwrap())["you"],
        joined["you"]
    );
    let (reason, detail) = refusal(worker.call(act(first, 9, "explore", None)).unwrap());
    assert!(matches!(reason, Reason::InvalidMove));
    assert!(detail.unwrap().contains("Descend into the well"));
    let step = || act(first, 10, "descend", None);
    let result = read(worker.call(step()).unwrap());
    assert_eq!(
        (you(&result, "depth"), you(&result, "place")),
        (&1.into(), &"well".into())
    );
    assert_eq!(read(worker.call(step()).unwrap()), result);
    assert!(matches!(
        refusal(worker.call(act(first, 10, "climb", None)).unwrap()).0,
        Reason::ChangedRetry
    ));
    assert!(matches!(
        refusal(worker.call(act(first, 11, "Bad Verb", None)).unwrap()).0,
        Reason::InvalidMove
    ));
    let renamed = read(worker.call(act(first, 12, "climb", None)).unwrap());
    assert_eq!(you(&renamed, "place"), "town");
    let renamed = read(worker.call(act(first, 13, "name", Some("Mara"))).unwrap());
    assert_eq!(you(&renamed, "name"), "Mara");
    read(worker.call(Operation::Join { player: second }).unwrap());
    let (_, taken) = refusal(worker.call(act(second, 14, "name", Some("mara"))).unwrap());
    assert!(taken.unwrap().contains("already goes by"));
    drop(worker);
    let mut worker = launch(&state);
    assert_eq!(read(worker.call(step()).unwrap()), result);
    let seen = read(worker.call(Operation::Read { player: second }).unwrap());
    assert_eq!(seen["delvers"], 2);
    assert!(
        seen["board"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "Mara")
    );
    assert!(
        seen["news"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["text"].as_str().unwrap().contains("arrived in town"))
    );
    assert!(matches!(
        refusal(worker.call(Operation::Read { player: outside }).unwrap()).0,
        Reason::NotJoined
    ));
}

#[test]
fn the_three_chamber_demo_save_is_replaced_by_deepwell_on_first_open() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("game.sqlite");
    {
        let db = rusqlite::Connection::open(&state).unwrap();
        db.execute_batch(
            "CREATE TABLE players(player BLOB PRIMARY KEY, seat INTEGER) STRICT;
             CREATE TABLE dungeon(turn INTEGER NOT NULL, chamber INTEGER NOT NULL, stamina INTEGER NOT NULL) STRICT;
             INSERT INTO dungeon VALUES (0,2,1);
             CREATE TABLE receipts(player BLOB NOT NULL, id BLOB NOT NULL, action TEXT NOT NULL, result TEXT NOT NULL) STRICT;
             PRAGMA application_id=1111639885; PRAGMA user_version=1;",
        )
        .unwrap();
    }
    let mut worker = launch(&state);
    let joined = read(worker.call(Operation::Join { player: player(1) }).unwrap());
    assert_eq!(joined["delvers"], 1);
    drop(worker);
    let db = rusqlite::Connection::open(&state).unwrap();
    let schema: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(schema, 2);
    assert!(db.prepare("SELECT 1 FROM dungeon").is_err());
}

fn exported(body: ResultBody) -> String {
    match body {
        ResultBody::Exported {
            snapshot,
            passport_schema,
            ..
        } => {
            assert_eq!(passport_schema, 1);
            snapshot
        }
        other => panic!("expected an export, received {other:?}"),
    }
}

#[test]
fn passport_fixtures_export_inspect_import_duplicate_and_refuse() {
    let directory = tempfile::tempdir().unwrap();
    let origin_state = directory.path().join("origin.sqlite");
    let destination_state = directory.path().join("destination.sqlite");
    let mut origin = launch(&origin_state);
    let hero = player(1);
    read(origin.call(Operation::Join { player: hero }).unwrap());
    read(origin.call(act(hero, 1, "name", Some("Mara"))).unwrap());
    // Give the delver some history so the snapshot carries more than defaults.
    {
        drop(origin);
        let db = rusqlite::Connection::open(&origin_state).unwrap();
        db.execute(
            "UPDATE characters SET level=3,xp=7,max_hp=40,hp=12,gold=950,weapon=2,armor=1,potions=4,deepest=4,kills=21",
            [],
        )
        .unwrap();
        origin = launch(&origin_state);
    }
    read(origin.call(act(hero, 2, "descend", None)).unwrap());
    let (reason, _) = refusal(
        origin
            .call(Operation::ExportCharacter {
                player: hero,
                export: [7; 16],
            })
            .unwrap(),
    );
    assert!(matches!(reason, Reason::InvalidMove));
    read(origin.call(act(hero, 3, "climb", None)).unwrap());
    let snapshot = exported(
        origin
            .call(Operation::ExportCharacter {
                player: hero,
                export: [7; 16],
            })
            .unwrap(),
    );
    assert_eq!(
        exported(
            origin
                .call(Operation::ExportCharacter {
                    player: hero,
                    export: [7; 16]
                })
                .unwrap()
        ),
        snapshot,
        "a retried export returns the original snapshot"
    );
    let parsed: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
    assert_eq!(
        (
            parsed["name"].as_str(),
            parsed["level"].as_i64(),
            parsed["predecessor"].as_str()
        ),
        (Some("Mara"), Some(3), None)
    );
    let second = exported(
        origin
            .call(Operation::ExportCharacter {
                player: hero,
                export: [8; 16],
            })
            .unwrap(),
    );
    let second: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["predecessor"], hex::encode([7; 16]));

    let mut destination = launch(&destination_state);
    match destination
        .call(Operation::InspectImport {
            snapshot: snapshot.clone(),
        })
        .unwrap()
    {
        ResultBody::Inspected {
            summary,
            passport_schema,
            ..
        } => {
            assert_eq!(passport_schema, 1);
            assert!(summary.starts_with("Mara · level 3"));
        }
        other => panic!("expected an inspection, received {other:?}"),
    }
    let mut unsupported = parsed.clone();
    unsupported["passport_schema"] = 2.into();
    assert!(matches!(
        refusal(
            destination
                .call(Operation::InspectImport {
                    snapshot: unsupported.to_string()
                })
                .unwrap()
        )
        .0,
        Reason::Incompatible
    ));
    let mut inflated = parsed.clone();
    inflated["max_hp"] = 999.into();
    assert!(matches!(
        refusal(
            destination
                .call(Operation::InspectImport {
                    snapshot: inflated.to_string()
                })
                .unwrap()
        )
        .0,
        Reason::Incompatible
    ));

    let traveller = player(4);
    let accept = |who: PlayerId, export: [u8; 16], snapshot: &str| Operation::AcceptImport {
        player: who,
        export,
        origin: "node:origin-test".into(),
        snapshot: snapshot.into(),
    };
    assert!(
        matches!(
            refusal(
                destination
                    .call(accept(traveller, [9; 16], &snapshot))
                    .unwrap()
            )
            .0,
            Reason::Incompatible
        ),
        "the export ID in the envelope must match the snapshot"
    );
    let arrived = read(
        destination
            .call(accept(traveller, [7; 16], &snapshot))
            .unwrap(),
    );
    assert_eq!(you(&arrived, "name"), "Mara");
    assert_eq!(you(&arrived, "level"), 3);
    assert_eq!(
        you(&arrived, "gold"),
        200,
        "destination policy caps arriving gold"
    );
    assert_eq!(you(&arrived, "hp"), 40);
    assert_eq!(
        you(&arrived, "origins")[0].as_str().unwrap(),
        format!("node:origin-test:{}", parsed["character"].as_str().unwrap())
    );
    assert!(
        arrived["news"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Game Passport")
    );
    // Duplicate import returns the current result instead of a second branch.
    assert_eq!(
        read(
            destination
                .call(accept(traveller, [7; 16], &snapshot))
                .unwrap()
        )["you"],
        arrived["you"]
    );
    let stranger = player(5);
    assert!(matches!(
        refusal(
            destination
                .call(accept(stranger, [7; 16], &snapshot))
                .unwrap()
        )
        .0,
        Reason::Incompatible
    ));
    // A delver with progress is never overwritten.
    let local = player(6);
    read(destination.call(Operation::Join { player: local }).unwrap());
    destination.call(act(local, 1, "descend", None)).unwrap();
    destination.call(act(local, 2, "deeper", None)).unwrap();
    let (reason, detail) = refusal(
        destination
            .call(accept(local, [8; 16], &second.to_string()))
            .unwrap(),
    );
    assert!(matches!(reason, Reason::Incompatible));
    assert!(detail.unwrap().contains("fresh delver"));
    // The origin keeps its own playable delver.
    let home = read(origin.call(Operation::Read { player: hero }).unwrap());
    assert_eq!(
        (you(&home, "name"), you(&home, "gold")),
        (&"Mara".into(), &950.into())
    );
}

#[cfg(unix)]
#[test]
fn socket_activated_worker_uses_the_same_protocol_and_exits_when_the_core_disconnects() {
    use std::{
        os::{fd::OwnedFd, unix::net::UnixListener},
        process::{Command, Stdio},
    };
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("game.sqlite");
    let socket = directory.path().join("worker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let manifest = Manifest::parse(include_bytes!("../manifest.json")).unwrap();
    let executable = env!("CARGO_BIN_EXE_bbsbox-demo-worker");

    let server = std::thread::spawn(move || {
        let (connection, _) = listener.accept().unwrap();
        let stdin = OwnedFd::from(connection.try_clone().unwrap());
        let stdout = OwnedFd::from(connection);
        Command::new(executable)
            .arg("--state")
            .arg(state)
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .spawn()
            .unwrap()
    });
    let mut worker = Worker::connect(&socket, &manifest, Duration::from_secs(3)).unwrap();
    let mut child = server.join().unwrap();
    let first = player(1);
    assert_eq!(
        you(
            &read(worker.call(Operation::Join { player: first }).unwrap()),
            "level"
        ),
        1
    );
    drop(worker);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("game worker stayed up after the core disconnected");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn coordinator_copies_a_real_worker_checkpoint_and_resumes_only_the_matching_fence() {
    let directory = tempfile::tempdir().unwrap();
    let live = directory.path().join("live");
    std::fs::create_dir(&live).unwrap();
    let state = live.join("game.sqlite");
    let staged = directory.path().join("staged");
    let manifest = Manifest::parse(include_bytes!("../manifest.json")).unwrap();
    let executable = Path::new(env!("CARGO_BIN_EXE_bbsbox-demo-worker"));
    let start = |path: &Path| Worker::launch(executable, path, &manifest, Duration::from_secs(4));
    let mut worker = start(&state).unwrap();
    assert!(start(&state).is_err());
    let first = player(1);
    let second = player(2);
    worker.call(Operation::Join { player: first }).unwrap();
    worker.call(Operation::Join { player: second }).unwrap();
    worker.pause([1; 16]).unwrap();
    assert!(worker.resume([2; 16]).is_err());
    let move_one = || act(first, 9, "descend", None);
    assert!(matches!(
        refusal(worker.call(move_one()).unwrap()).0,
        Reason::Paused
    ));
    worker.resume([1; 16]).unwrap();
    let expected = read(worker.call(move_one()).unwrap());
    let games = vec![manifest.game_id().to_owned()];
    with_checkpoints(
        &games,
        &mut [Registration {
            game_id: manifest.game_id(),
            state_root: &live,
            worker: &mut worker,
        }],
        &staged,
        Limits::default(),
        |records| {
            assert_eq!(records[0].worker_version, manifest.worker_version());
            assert_eq!(records[0].state_schema, manifest.state_schema());
            assert_eq!(records[0].files[0].path, "state.sqlite");
            Ok(())
        },
    )
    .unwrap();
    assert!(std::fs::read_dir(&live).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("checkpoint-")
    }));
    let later = read(worker.call(act(second, 8, "descend", None)).unwrap());
    assert_eq!(you(&later, "depth"), 1);
    let mut restored = start(&staged.join(manifest.game_id()).join("state.sqlite")).unwrap();
    assert_eq!(read(restored.call(move_one()).unwrap()), expected);
}
