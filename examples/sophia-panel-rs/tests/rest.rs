//! The panel sleeps after an indicator object that arrives late.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(dead_code, unexpected_cfgs)]
#[path = "../../../crates/sophia-shell-client/tests/support/file_wire_peer.rs"]
mod file_wire_peer;
#[path = "../src/rest.rs"]
mod rest;
use file_wire_peer::{EPOCH, Object, Peer, Profile, WAIT};
use sophia_shell_client::{ShellClientOptions, ShellConnection};
use sophia_shell_protocol::{shell_files::*, *};
use std::{
    os::unix::net::UnixListener,
    time::{Duration, Instant},
};

const SLEEP: Duration = Duration::from_millis(100);

fn connect() -> (ShellConnection, Peer) {
    let required =
        SOPHIA_SHELL_CAPABILITY_DESCRIPTOR_SWITCHER | SOPHIA_SHELL_CAPABILITY_CONTENT_SURFACE;
    let profile = Profile {
        role: "bar",
        revision: 6,
        capabilities: required | SOPHIA_SHELL_CAPABILITY_VIEW_INDICATORS,
        limits_published: false,
    };
    let path = std::env::temp_dir().join(format!("sophia-panel-rest-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let peer = std::thread::spawn(move || Peer::handshake(listener, profile));
    let connection = ShellConnection::connect_files(
        &path,
        ShellClientOptions {
            minimum_revision: 5,
            maximum_revision: 6,
            required_capabilities: required,
            handshake_timeout: WAIT,
        },
    );
    let peer = peer.join().unwrap();
    let _ = std::fs::remove_file(&path);
    (connection.unwrap(), peer)
}

/// Alternate the peer and the client until `done`.
fn drive(
    connection: &mut ShellConnection,
    peer: &mut Peer,
    done: impl Fn(&ShellConnection, &Peer) -> bool,
) {
    let end = Instant::now() + WAIT;
    while !done(connection, peer) {
        assert!(Instant::now() < end, "the exchange stalled");
        peer.pump();
        connection.poll_io().unwrap();
    }
}

#[test]
fn a_late_indicator_object_does_not_end_every_sleep() {
    let (mut connection, mut peer) = connect();
    connection.set_automatic_event_delivery(false).unwrap();
    let object = encode_shell_file_indicators(
        ShellFileHeader {
            kind: ShellFileKind::Indicators,
            connection_epoch: EPOCH,
            submission_id: 0,
            sequence: 0,
        },
        &ShellFileIndicators {
            transaction: TransactionId::from_raw(60),
            snapshot: ShellIndicatorSnapshot {
                connection_epoch: EPOCH,
                generation: 1,
                active_output: None,
                statuses: vec![],
                indicators: vec![],
            },
        },
    )
    .unwrap();
    let object = Object {
        qid: 5,
        bytes: object,
        chunk: usize::MAX,
    };
    peer.objects.insert("indicators".into(), object);
    peer.hold_object_reads = true;
    let event = peer.published(ShellFileKind::Indicators, 1, 5);
    peer.push(event);
    drive(&mut connection, &mut peer, |c, _| {
        c.journal_event().is_some()
    });
    // The panel handles the event while the object is still on its way.
    connection.consume_journal_event().unwrap();
    assert!(connection.take_indicators().unwrap().is_none());
    drive(&mut connection, &mut peer, |_, p| !p.opens.is_empty());
    peer.release_object_reads();
    drive(&mut connection, &mut peer, |c, p| {
        !p.object_reads.is_empty() && c.io_interest().unwrap().immediate
    });
    // Let everything else settle, so that only the object is left.
    for _ in 0..20 {
        peer.pump();
        connection.poll_io().unwrap();
    }
    let start = Instant::now();
    connection.wait_for_io(SLEEP).unwrap();
    assert!(start.elapsed() < SLEEP, "an unread object ends the wait");

    let start = Instant::now();
    rest::rest(&mut connection, SLEEP).unwrap();
    assert!(start.elapsed() >= SLEEP, "the panel did not sleep");
    assert!(connection.take_indicators().unwrap().is_none());
}
