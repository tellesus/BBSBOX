// SPDX-License-Identifier: AGPL-3.0-or-later
//! M15 public slices A–B: two-node selected exchange, subscription changes, reordered and
//! interrupted transfers, missing dependencies and mixed versions.
mod support;
use bbsbox_storage::disk::Class;
use bbsbox_sync::{
    Error, Feed,
    protocol::{self, Hello, ModuleVersion, Server},
};
use support::{Direct, Node, exchange};

fn pair() -> (Node, Node) {
    let mut a = Node::new("a");
    let mut b = Node::new("b");
    a.pin(&b);
    b.pin(&a);
    (a, b)
}

#[test]
fn selected_board_crosses_both_ways_and_others_stay_home() {
    let (mut a, mut b) = pair();
    let commons = a.board("commons");
    let unselected = a.board("garden");
    let elsewhere = a.board("swap");
    let meetup = a.thread(&commons, "Meetup", 5);
    a.thread(&unselected, "Tomatoes", 6);
    a.thread(&elsewhere, "Bikes", 7);
    // AC05: one shared board is selected by both sides; two others stay unselected.
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    let server_a = Server::new(&a.signer);
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert_eq!(report.negotiated.scopes, vec![commons.clone()]);
    assert_eq!(report.pulled.accepted, 2);
    assert_eq!(b.board_names(), vec!["commons"]);
    assert_eq!(b.posts(&commons), vec!["Meetup"]);

    // B's neighbor replies; the next exchange pushes it back to A.
    b.reply(&commons, meetup, "I'll bring chairs", 3);
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert_eq!(report.pulled.accepted, 0);
    assert_eq!(report.pushed.accepted, 1);
    assert_eq!(a.posts(&commons), vec!["I'll bring chairs", "Meetup"]);
    // A repeat exchange moves nothing new.
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert_eq!((report.pulled, report.pushed), Default::default());

    // A pulls from B as well; symmetric and idempotent.
    let server_b = Server::new(&b.signer);
    let report = exchange(&mut a, &mut b, &server_b).unwrap();
    assert_eq!(report.pulled.accepted + report.pushed.accepted, 0);
    let last =
        b.db.write(Class::Control, 65536, |tx| {
            bbsbox_sync::last_contact(tx, &a.node())
        })
        .unwrap();
    assert_eq!(last.unwrap().outcome, "exchanged");
}

#[test]
fn unsubscribe_stops_future_exchange_and_keeps_history() {
    let (mut a, mut b) = pair();
    let commons = a.board("commons");
    a.thread(&commons, "First", 1);
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    let server_a = Server::new(&a.signer);
    exchange(&mut b, &mut a, &server_a).unwrap();
    assert_eq!(b.posts(&commons), vec!["First"]);

    // Receiver unsubscribes: no further offers, history retained.
    let node_a = a.node();
    b.db.write(Class::Control, 65536, |tx| {
        bbsbox_sync::unsubscribe(tx, &node_a, &commons)
    })
    .unwrap();
    a.thread(&commons, "Second", 2);
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert!(report.negotiated.scopes.is_empty());
    assert_eq!(b.posts(&commons), vec!["First"]);

    // Sender-side policy alone also blocks: B resubscribes, A has not re-offered.
    b.subscribe(&a, &commons);
    let node_b = b.node();
    a.db.write(Class::Control, 65536, |tx| {
        bbsbox_sync::unsubscribe(tx, &node_b, &commons)
    })
    .unwrap();
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert!(report.negotiated.scopes.is_empty());
    assert_eq!(b.posts(&commons), vec!["First"]);

    // Resubscribing on both sides catches up from the retained summary.
    a.subscribe(&b, &commons);
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert_eq!(report.pulled.accepted, 1);
    assert_eq!(b.posts(&commons), vec!["First", "Second"]);
}

#[test]
fn disabled_or_unknown_peers_are_refused_and_local_content_stays() {
    let (mut a, mut b) = pair();
    let commons = a.board("commons");
    a.thread(&commons, "Hello", 1);
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    let server_a = Server::new(&a.signer);
    exchange(&mut b, &mut a, &server_a).unwrap();

    let node_b = b.node();
    a.db.write(Class::Control, 65536, |tx| {
        bbsbox_sync::set_enabled(tx, &node_b, false)
    })
    .unwrap();
    let error = exchange(&mut b, &mut a, &server_a).unwrap_err();
    assert!(
        matches!(error, Error::Transport(ref why) if why.contains("disabled")),
        "{error:?}"
    );
    assert_eq!(b.posts(&commons), vec!["Hello"]);
    assert_eq!(a.posts(&commons), vec!["Hello"]);

    // The client refuses to dial a peer it disabled itself.
    let node_a = a.node();
    b.db.write(Class::Control, 65536, |tx| {
        bbsbox_sync::set_enabled(tx, &node_a, false)
    })
    .unwrap();
    assert!(matches!(
        exchange(&mut b, &mut a, &server_a),
        Err(Error::PeerDisabled)
    ));

    // A node that was never pinned cannot open a session.
    let mut stranger = Node::new("stranger");
    stranger.pin(&a);
    assert!(matches!(
        exchange(&mut stranger, &mut a, &server_a),
        Err(Error::Transport(ref why)) if why.contains("not pinned")
    ));
}

#[test]
fn requests_are_bound_to_their_session_and_cannot_be_replayed() {
    let (mut a, mut b) = pair();
    let commons = a.board("commons");
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    let server_a = Server::new(&a.signer);
    let node_a = a.node();
    let captured = {
        let mut transport = Direct::new(&server_a, &mut a);
        let feeds = support::feeds(&b.boards, b.version);
        protocol::exchange(&mut b.db, &b.signer, &feeds, &node_a, &mut transport, 1).unwrap();
        transport.captured
    };
    // Replaying a mid-session request (an inventory) fails authentication of the session state.
    let feeds = support::feeds(&a.boards, a.version);
    let replay = server_a.handle(&mut a.db, &a.signer, &feeds, &captured[1], 1);
    assert!(replay.is_err());
    // Tampering with a request breaks its signature.
    let mut tampered = captured[0].clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(
        server_a
            .handle(&mut a.db, &a.signer, &feeds, &tampered, 1)
            .is_err()
    );
}

#[test]
fn interrupted_exchange_keeps_progress_and_resumes() {
    let (mut a, mut b) = pair();
    let commons = a.board("commons");
    for n in 0..150 {
        a.thread(&commons, &format!("Thread {n:03}"), n);
    }
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    let server_a = Server::new(&a.signer);
    let node_a = a.node();
    {
        // Hello, inventory page 1, want page 1, then the link drops.
        let mut transport = Direct::new(&server_a, &mut a);
        transport.fail_after = Some(3);
        let feeds = support::feeds(&b.boards, b.version);
        let error = protocol::exchange(&mut b.db, &b.signer, &feeds, &node_a, &mut transport, 1)
            .unwrap_err();
        assert!(matches!(error, Error::Transport(_)), "{error:?}");
    }
    let partial = b.posts(&commons).len();
    assert!(partial > 0 && partial < 150, "{partial}");
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert_eq!(report.pulled.accepted as usize, 150 - partial);
    assert_eq!(b.posts(&commons).len(), 150);
}

#[test]
fn reordered_items_and_missing_dependencies_settle_across_three_nodes() {
    let (mut a, mut b) = pair();
    let mut c = Node::new("c");
    let commons = a.board("commons");
    let first = a.thread(&commons, "First", 1);
    a.thread(&commons, "Second", 2);
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    let server_a = Server::new(&a.signer);
    exchange(&mut b, &mut a, &server_a).unwrap();
    // B adds a reply in its own stream that depends on A's thread.
    let reply = b.reply(&commons, first, "Reply from B", 3);
    b.reply(&commons, reply, "Nested reply from B", 4);

    // C knows only B. B relays A's signed events unchanged; C gets everything reversed, so
    // predecessors and cross-stream dependencies arrive after the events that need them.
    b.pin(&c);
    c.pin(&b);
    b.subscribe(&c, &commons);
    c.subscribe(&b, &commons);
    let node_c = c.node();
    let feeds_b = support::feeds(&b.boards, b.version);
    let ids: Vec<_> =
        b.db.write(Class::Control, 65536, |tx| {
            let mut ids = vec![];
            for feed in &feeds_b {
                let (positions, _) =
                    bbsbox_sync::inventory(tx, feed, &commons, &Default::default(), None, 100)?;
                ids.extend(positions.into_iter().map(|p| p.id));
            }
            bbsbox_sync::items(tx, &feeds_b, &node_c, &ids, bbsbox_sync::MAX_CHUNK_BYTES)
        })
        .unwrap();
    assert_eq!(ids.len(), 5);
    // Everything except A's board creation (the root every other event needs), newest first.
    let (roots, mut dependents): (Vec<_>, Vec<_>) = ids.iter().cloned().partition(|item| {
        bbsbox_event_codec::verify_signature(&item.envelope.0)
            .unwrap()
            .claims()
            .kind
            == "discussions.shared.board.create"
    });
    dependents.reverse();
    let feeds_c = support::feeds(&c.boards, c.version);
    let node_b = b.node();
    let commons_c = commons.clone();
    c.db.write(Class::Content, 1 << 20, |tx| {
        let allowed =
            |conn: &rusqlite::Connection, r: &str| bbsbox_sync::subscribed(conn, &node_b, r);
        let delivery = bbsbox_event_core::Delivery {
            source: bbsbox_sync::peer_source(&node_b),
            transfer: "test".into(),
        };
        let staged = bbsbox_sync::import(tx, &feeds_c, &delivery, &allowed, &[], &dependents)?;
        assert_eq!((staged.accepted, staged.staged), (0, 4));
        let rest = bbsbox_sync::import(tx, &feeds_c, &delivery, &allowed, &[], &roots)?;
        assert_eq!(rest.accepted, 1);
        // The staged dependents settled in the same pass.
        let staged_left = bbsbox_event_core::integration::pending(tx, None, 100)?.len();
        assert_eq!(staged_left, 0);
        Ok::<_, bbsbox_sync::Error>(())
    })
    .unwrap();
    // Duplicates are recognized, not re-applied.
    let again =
        c.db.write(Class::Content, 1 << 20, |tx| {
            let allowed =
                |conn: &rusqlite::Connection, r: &str| bbsbox_sync::subscribed(conn, &node_b, r);
            let delivery = bbsbox_event_core::Delivery {
                source: bbsbox_sync::peer_source(&node_b),
                transfer: "test2".into(),
            };
            bbsbox_sync::import(tx, &feeds_c, &delivery, &allowed, &[], &ids)
        })
        .unwrap();
    assert_eq!(again.duplicate, 5);
    assert_eq!(
        c.posts(&commons_c),
        vec!["First", "Second", "Reply from B", "Nested reply from B"]
    );
}

#[test]
fn unsubscribed_items_are_refused_before_retention() {
    let (mut a, mut b) = pair();
    let commons = a.board("commons");
    let garden = a.board("garden");
    a.subscribe(&b, &commons);
    a.subscribe(&b, &garden);
    b.subscribe(&a, &commons);
    let node_b = b.node();
    let feeds_a = support::feeds(&a.boards, a.version);
    let items =
        a.db.write(Class::Control, 65536, |tx| {
            let mut ids = vec![];
            for resource in [&commons, &garden] {
                let (positions, _) = bbsbox_sync::inventory(
                    tx,
                    &feeds_a[0],
                    resource,
                    &Default::default(),
                    None,
                    100,
                )?;
                ids.extend(positions.into_iter().map(|p| p.id));
            }
            bbsbox_sync::items(tx, &feeds_a, &node_b, &ids, bbsbox_sync::MAX_CHUNK_BYTES)
        })
        .unwrap();
    assert_eq!(items.len(), 2);
    let node_a = a.node();
    let feeds_b = support::feeds(&b.boards, b.version);
    let report =
        b.db.write(Class::Content, 1 << 20, |tx| {
            let allowed =
                |conn: &rusqlite::Connection, r: &str| bbsbox_sync::subscribed(conn, &node_a, r);
            let delivery = bbsbox_event_core::Delivery {
                source: bbsbox_sync::peer_source(&node_a),
                transfer: "test".into(),
            };
            bbsbox_sync::import(tx, &feeds_b, &delivery, &allowed, &[], &items)
        })
        .unwrap();
    assert_eq!((report.accepted, report.refused), (1, 1));
    let raw: i64 =
        b.db.write(Class::Control, 65536, |tx| {
            tx.query_row(
                "SELECT count(*) FROM events_raw WHERE first_source LIKE 'peer:%'",
                [],
                |r| r.get(0),
            )
            .map_err(bbsbox_sync::Error::from)
        })
        .unwrap();
    assert_eq!(raw, 1);
}

#[test]
fn mixed_versions_decline_only_the_incompatible_module() {
    let (mut a, mut b) = pair();
    let commons = a.board("commons");
    a.thread(&commons, "Hello", 1);
    a.subscribe(&b, &commons);
    b.subscribe(&a, &commons);
    // A runs a newer shared-board module; B declines that module but the session completes.
    a.version = 2;
    let server_a = Server::new(&a.signer);
    let report = exchange(&mut b, &mut a, &server_a).unwrap();
    assert_eq!(report.negotiated.declined, vec!["discussions.shared"]);
    assert!(report.negotiated.scopes.is_empty());
    assert!(b.posts(&commons).is_empty());

    // Pure negotiation: another module continues while one is declined; a different core
    // protocol is refused with an understandable reason.
    let feeds = support::feeds(&b.boards, b.version);
    let mut hello = Hello::new(&feeds, vec![commons.clone(), "notes/x".into()]);
    hello.modules = vec![
        ModuleVersion {
            id: "discussions.shared".into(),
            version: 1,
        },
        ModuleVersion {
            id: "notes".into(),
            version: 9,
        },
    ];
    let negotiated = protocol::negotiate(&feeds, std::slice::from_ref(&commons), &hello).unwrap();
    assert_eq!(negotiated.scopes, vec![commons.clone()]);
    assert!(negotiated.declined.is_empty());
    hello.event_major = 2;
    let error = protocol::negotiate(&feeds, std::slice::from_ref(&commons), &hello).unwrap_err();
    assert!(
        error.to_string().contains("signed event protocol 2.x"),
        "{error}"
    );
    hello.event_major = 1;
    hello.protocol = "bbsbox.sync/v2".into();
    assert!(matches!(
        protocol::negotiate(&feeds, &[commons], &hello),
        Err(Error::Incompatible(_))
    ));
    let _unused: Option<Feed<'_>> = None;
}
