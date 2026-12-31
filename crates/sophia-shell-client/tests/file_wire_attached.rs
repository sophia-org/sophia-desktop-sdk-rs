//! Supplied admission over a real SDK pipeline, not a Factotum verdict.
#[allow(dead_code)]
#[path = "support/file_wire_peer.rs"]
mod file_wire_peer;

use file_wire_peer::{EPOCH, Peer, Profile, WAIT};
use sophia_9p_client::pipeline::{Pipeline, PipelineLimits, Reply};
use sophia_shell_client::{ShellClientOptions, ShellConnection};
use std::{os::unix::net::UnixListener, time::Instant};

#[test]
fn shell_profiles_continue_on_the_exact_attached_pipeline() {
    for (role, revision, capabilities) in [
        ("bar", 6, 0x83),
        ("launcher", 7, 0x9a0),
        ("dock", 8, 0x11a2),
        ("edge", 10, 0x8182),
        ("descriptor", 8, 3),
    ] {
        let path =
            std::env::temp_dir().join(format!("shell-attached-{role}-{}", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let profile = Profile {
            role,
            revision,
            capabilities,
            limits_published: role != "descriptor",
        };
        let peer = std::thread::spawn(move || Peer::handshake(listener, profile));
        let mut pipeline = Pipeline::connect(&path, PipelineLimits::default(), WAIT).unwrap();
        let (tag, root) = pipeline.attach(b"supplied", role.as_bytes()).unwrap();
        assert!(matches!(
            pipeline.wait(tag, Instant::now() + WAIT).unwrap(),
            Reply::Attach(_)
        ));
        let connection = ShellConnection::from_attached(
            pipeline,
            root,
            ShellClientOptions {
                minimum_revision: revision,
                maximum_revision: revision,
                required_capabilities: capabilities,
                handshake_timeout: WAIT,
            },
        )
        .unwrap();
        let peer = peer.join().unwrap();
        assert_eq!(
            peer.attaches, 1,
            "shell handoff preserves the existing attach"
        );
        assert_eq!(connection.connection_epoch(), EPOCH);
        assert_eq!(connection.welcome().selected_revision, revision);
        assert_eq!(
            peer.acks.iter().map(|ack| ack.sequence).collect::<Vec<_>>(),
            [1, 2]
        );
        std::fs::remove_file(path).unwrap();
    }
}

/// Only the explicit experimental feature may offer the bar-only pull profile.
#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "panel-pull",
    not(feature = "experimental-panel-pull")
))]
#[test]
fn the_default_build_refuses_the_bar_only_pull_profile() {
    let path = std::env::temp_dir().join(format!("shell-bar-only-{}", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    let peer = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        // Answer Tversion and Tattach, then count anything sent after them.
        for reply in [101u8, 105] {
            let mut size = [0; 4];
            stream.read_exact(&mut size).unwrap();
            let mut body = vec![0; u32::from_le_bytes(size) as usize - 4];
            stream.read_exact(&mut body).unwrap();
            let mut out = vec![reply, body[1], body[2]];
            if reply == 101 {
                out.extend_from_slice(&body[3..]);
            } else {
                out.extend_from_slice(&[0x80; 13]);
            }
            let mut frame = (out.len() as u32 + 4).to_le_bytes().to_vec();
            frame.append(&mut out);
            stream.write_all(&frame).unwrap();
        }
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        rest.len()
    });
    let mut pipeline = Pipeline::connect(&path, PipelineLimits::default(), WAIT).unwrap();
    let (tag, root) = pipeline.attach(b"supplied", b"bar").unwrap();
    pipeline.wait(tag, Instant::now() + WAIT).unwrap();
    let mut options = ShellClientOptions::panel_pull(WAIT);
    options.required_capabilities = 0x1004_0781;
    assert!(matches!(
        ShellConnection::from_attached(pipeline, root, options),
        Err(sophia_shell_client::ShellClientError::MissingCapability)
    ));
    assert_eq!(peer.join().unwrap(), 0, "nothing is offered");
    std::fs::remove_file(path).unwrap();
}
