// SPDX-License-Identifier: AGPL-3.0-or-later
//! M16 public slices A–B: collect/carry/deliver/return with files only, plus signature, version,
//! chunk and interrupted-transfer checks.
#[path = "../../sync/tests/support/mod.rs"]
mod support;
use bbsbox_discussions::shared::SharedChange;
use bbsbox_pigeon::{ChunkState, Error};
use bbsbox_storage::disk::Class;
use support::{Node, feeds};

fn node(name: &str) -> Node {
    Node::with(name, bbsbox_pigeon::migrations())
}
fn pair() -> (Node, Node, String) {
    let mut a = node("a");
    let mut b = node("b");
    a.pin(&b);
    b.pin(&a);
    let commons = a.board("commons");
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    (a, b, commons)
}
fn export(from: &mut Node, to: &Node) -> bbsbox_pigeon::Exported {
    let destination = to.node();
    let feeds = feeds(&from.boards, from.version);
    bbsbox_pigeon::export(&mut from.db, &from.signer, &feeds, &destination, 100).unwrap()
}
fn import(at: &mut Node, lump: &[u8]) -> Result<bbsbox_pigeon::LumpReport, Error> {
    let feeds = feeds(&at.boards, at.version);
    bbsbox_pigeon::import(&mut at.db, &at.signer, &feeds, lump, 200)
}
fn receipt(at: &mut Node, lump: &[u8]) -> Vec<u8> {
    let feeds = feeds(&at.boards, at.version);
    bbsbox_pigeon::receipt(&mut at.db, &at.signer, &feeds, lump, 300).unwrap()
}
fn long_thread(n: usize) -> String {
    format!("{n:03} {}", "neighborhood news ".repeat(1700))
}

#[test]
fn courier_round_trip_with_files_only_and_incremental_follow_up() {
    let (mut a, mut b, commons) = pair();
    a.thread(&commons, "Meetup", 1);
    // Collect: A writes a lump for B to a file on removable media.
    let media = tempfile::tempdir().unwrap();
    let path = media.path().join("to-b.bbslump");
    let lump = export(&mut a, &b);
    assert_eq!(lump.events, 2);
    std::fs::write(&path, &lump.bytes).unwrap();

    // Carry: the courier checks the file with no node or database.
    let carried = std::fs::read(&path).unwrap();
    let parsed = bbsbox_pigeon::parse(&carried).unwrap();
    assert!(
        parsed
            .chunks
            .iter()
            .all(|c| matches!(c, ChunkState::Intact(_)))
    );
    let view = bbsbox_pigeon::describe(&parsed);
    assert_eq!(view["events"], 2);
    assert_eq!(view["scopes"][0], commons.as_str());

    // Deliver: B imports and signs a receipt.
    let report = import(&mut b, &carried).unwrap();
    assert!(report.complete);
    assert_eq!(report.events.accepted, 2);
    assert_eq!(b.posts(&commons), vec!["Meetup"]);
    let signed = receipt(&mut b, &carried);
    let returned = bbsbox_pigeon::parse_receipt(&signed).unwrap();
    assert_eq!((returned.chunks_done, returned.events.accepted), (1, 2));

    // Return: A applies the receipt; the next lump carries only what B lacks.
    let applied = bbsbox_pigeon::apply_receipt(&mut a.db, &a.signer, &signed, 400).unwrap();
    assert_eq!(applied.dispatch, lump.dispatch);
    a.thread(&commons, "Second", 2);
    let next = export(&mut a, &b);
    assert_eq!((next.dispatch, next.events), (lump.dispatch + 1, 1));
    let report = import(&mut b, &next.bytes).unwrap();
    assert_eq!(report.events.accepted, 1);
    assert_eq!(b.posts(&commons), vec!["Meetup", "Second"]);

    // B's replies ride back the other way through the same importer.
    let thread = a.thread(&commons, "Third", 3);
    let third = export(&mut a, &b);
    import(&mut b, &third.bytes).unwrap();
    b.record(
        Some(&commons),
        SharedChange::Reply {
            parent: thread,
            text: "Count me in",
        },
        4,
    );
    let back = export(&mut b, &a);
    let report = import(&mut a, &back.bytes).unwrap();
    assert_eq!(report.events.accepted, 1);
    assert!(a.posts(&commons).contains(&"Count me in".to_string()));
}

#[test]
fn old_lumps_duplicates_and_irrelevant_content_change_nothing() {
    let (mut a, mut b, commons) = pair();
    a.thread(&commons, "One", 1);
    let first = export(&mut a, &b);
    import(&mut b, &first.bytes).unwrap();
    // Replaying the same old lump: every chunk was already imported.
    let again = import(&mut b, &first.bytes).unwrap();
    assert_eq!((again.already_imported, again.imported_now), (1, 0));
    assert!(again.complete);
    // A new lump (no receipt came back) repeats known events plus one new one.
    a.thread(&commons, "Two", 2);
    let overlap = export(&mut a, &b);
    assert_eq!(overlap.events, 3);
    let report = import(&mut b, &overlap.bytes).unwrap();
    assert_eq!((report.events.accepted, report.events.duplicate), (1, 2));
    assert_eq!(b.posts(&commons), vec!["One", "Two"]);
}

#[test]
fn interrupted_and_damaged_copies_import_intact_chunks_and_resume() {
    let (mut a, mut b, commons) = pair();
    for n in 0..24 {
        a.thread(&commons, &format!("Thread {n:03}"), n as i64);
    }
    // Large posts so the lump spans several chunks.
    let resource = commons.clone();
    for n in 0..24 {
        a.record(
            Some(&resource),
            SharedChange::Thread {
                title: "Long",
                text: &long_thread(n),
            },
            100 + n as i64,
        );
    }
    let lump = export(&mut a, &b);
    let parsed = bbsbox_pigeon::parse(&lump.bytes).unwrap();
    let chunks = parsed.chunks.len();
    assert!(chunks >= 3, "{chunks}");

    // The copy to USB was cut off halfway.
    let truncated = &lump.bytes[..lump.bytes.len() / 2];
    let partial = import(&mut b, truncated).unwrap();
    assert!(!partial.complete);
    assert!(partial.imported_now >= 1 && partial.missing >= 1);
    let partial_posts = b.posts(&commons).len();
    assert!(partial_posts > 0 && partial_posts < 48);

    // Another copy has one damaged chunk in the middle; intact chunks still go in.
    let mut damaged = lump.bytes.clone();
    let at = damaged.len() - 100;
    damaged[at] ^= 0x55;
    let report = import(&mut b, &damaged).unwrap();
    assert_eq!(report.corrupt, 1);
    assert!(!report.complete);

    // A good copy finishes the job; nothing is applied twice.
    let report = import(&mut b, &lump.bytes).unwrap();
    assert!(report.complete);
    assert_eq!(report.imported_now, 1);
    assert_eq!(b.posts(&commons).len(), 48);
    let signed = receipt(&mut b, &lump.bytes);
    let returned = bbsbox_pigeon::parse_receipt(&signed).unwrap();
    assert_eq!(returned.chunks_done as usize, chunks);
    assert_eq!(returned.events.accepted, 49);
}

#[test]
fn signatures_addresses_stamps_and_versions_are_enforced() {
    let (mut a, mut b, commons) = pair();
    a.thread(&commons, "Hello", 1);
    let lump = export(&mut a, &b);

    // A changed manifest no longer verifies.
    let mut tampered = lump.bytes.clone();
    let position = tampered
        .windows(commons.len())
        .position(|w| w == commons.as_bytes())
        .unwrap();
    tampered[position + commons.len() - 1] ^= 1;
    assert!(matches!(
        bbsbox_pigeon::parse(&tampered),
        Err(Error::BadSignature)
    ));
    assert!(matches!(
        bbsbox_pigeon::parse(b"not a lump"),
        Err(Error::Malformed(_))
    ));

    // A third node that pins A still cannot import a lump addressed to B.
    let mut c = node("c");
    c.pin(&a);
    assert!(matches!(
        import(&mut c, &lump.bytes),
        Err(Error::NotAddressedHere)
    ));
    // A node that never pinned A refuses it outright.
    let mut stranger = node("stranger");
    assert!(matches!(
        import(&mut stranger, &lump.bytes),
        Err(Error::Sync(bbsbox_sync::Error::UnknownPeer))
    ));

    // Reusing a package stamp for different bytes is an error at the receiver.
    import(&mut b, &lump.bytes).unwrap();
    a.db.write(Class::Control, 65536, |tx| {
        tx.execute("DELETE FROM pigeon_dispatches", [])
            .map_err(bbsbox_sync::Error::from)
    })
    .unwrap();
    a.thread(&commons, "Different", 2);
    let reused = export(&mut a, &b);
    assert_eq!(reused.dispatch, lump.dispatch);
    assert!(matches!(
        import(&mut b, &reused.bytes),
        Err(Error::StampReused)
    ));

    // A receiver on another module version declines that module's events but keeps the lump.
    let mut d = node("d");
    a.pin(&d);
    d.pin(&a);
    a.subscribe(&d, &commons);
    d.subscribe(&a, &commons);
    d.version = 2;
    let lump = export(&mut a, &d);
    let report = import(&mut d, &lump.bytes).unwrap();
    assert_eq!(report.declined, vec!["discussions.shared"]);
    assert_eq!(report.events.accepted, 0);
    assert!(report.events.refused > 0);
}
