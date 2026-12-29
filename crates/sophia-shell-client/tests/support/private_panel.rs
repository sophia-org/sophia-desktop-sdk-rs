use super::*;
use std::io::Read;

const GRANT: ContentGrant = ContentGrant {
    connection_epoch: 7,
    content_grant_epoch: 7,
};

fn request() -> [u8; 96] {
    let mut bytes = [0u8; 96];
    bytes[..8].copy_from_slice(b"PT3Q\x60\0\0\0");
    for (slot, value) in bytes[8..64]
        .chunks_exact_mut(8)
        .zip([7u64, 7, 7, 9, 3, 3, 1])
    {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    bytes[72..76].copy_from_slice(&1920u32.to_le_bytes());
    bytes[76..80].copy_from_slice(&24u32.to_le_bytes());
    bytes[80..88].copy_from_slice(&184320u64.to_le_bytes());
    bytes
}

fn status(state: u16, reason: u16, bytes: u64) -> Vec<u8> {
    encode_shell_file_resource_status(
        ShellFileHeader {
            kind: ShellFileKind::ResourceStatus,
            connection_epoch: 7,
            submission_id: 0,
            sequence: 10,
        },
        &ShellFileTransactionRecord {
            transaction: TransactionId::from_raw(3),
            record: ShellContentRecord::ResourceStatus(ContentResourceStatus {
                grant: GRANT,
                resource: ContentResourceId {
                    id: 3,
                    generation: 1,
                },
                status: state,
                reason,
                next_ordinal: 0,
                admitted_bytes: bytes,
            }),
        },
    )
    .unwrap()
}

fn release() -> [u8; 96] {
    let mut b = request();
    b[3] = b'R';
    b[32] = 11;
    b[64..].fill(0);
    b
}

#[test]
fn every_request_identity_is_bound() {
    let check = |b: &[u8]| Expect::Request(3).verify(GRANT, 9, b);
    check(&request()).unwrap();
    for at in (8..64).step_by(8) {
        let mut b = request();
        b[at] ^= 1;
        assert!(check(&b).is_err(), "offset {at}");
    }
}

#[test]
fn rectangle_overflow_and_short_lengths_are_refused() {
    let check = |b: &[u8]| Expect::Request(3).verify(GRANT, 9, b);
    for at in [64, 68, 72, 76] {
        let mut b = request();
        b[at..at + 4].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(check(&b).is_err());
    }
    let mut b = request();
    assert!(check(&b[..95]).is_err());
    b[80..88].copy_from_slice(&184319u64.to_le_bytes());
    assert!(check(&b).is_err());
    assert!(
        Expect::Status(3)
            .verify(GRANT, 10, &status(2, 0, 184319))
            .is_err()
    );
}

#[test]
fn even_a_successful_release_cannot_stand_in_for_status() {
    let mut early = release();
    early[32] = 10;
    assert!(Expect::Status(3).verify(GRANT, 10, &early).is_err());
    Expect::Status(3)
        .verify(GRANT, 10, &status(2, 0, 184320))
        .unwrap();
    Expect::Release(3).verify(GRANT, 11, &release()).unwrap();
}

#[test]
fn cancellation_and_refusal_are_not_success() {
    assert!(
        Expect::Status(3)
            .verify(GRANT, 10, &status(4, 11, 0))
            .is_err()
    );
    assert!(
        Expect::Status(3)
            .verify(GRANT, 10, &status(3, 1, 0))
            .is_err()
    );
    let mut b = release();
    b[88] = 11;
    assert!(Expect::Release(3).verify(GRANT, 11, &b).is_err());
}

#[test]
fn failed_stream_and_expired_deadline_do_not_complete() {
    let (mut tx, mut rx) = UnixStream::pair().unwrap();
    let pixels = vec![0x55; FRAME_BYTES];
    assert!(send(&mut tx, 3, &pixels, Instant::now()).is_err());
    rx.set_nonblocking(true).unwrap();
    assert_eq!(
        rx.read(&mut [0; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(rx);
    assert!(send(&mut tx, 3, &pixels, Instant::now() + WAIT).is_err());
}

#[test]
fn pinned_session_examples_match_every_control_byte() {
    let grant = ContentGrant {
        connection_epoch: 41,
        content_grant_epoch: 41,
    };
    let mut lines = include_str!("../../../../spec/golden/private-panel-pt3.tsv").lines();
    for tag in ["PT3D", "PT3O", "PT3Q", "PT3R"] {
        let (kind, hex) = lines.next().unwrap().split_once('\t').unwrap();
        assert_eq!(kind, tag);
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let accepts = |record: &[u8]| match tag {
            "PT3D" => discovery(41) == record,
            "PT3O" => offer(41, 1) == record,
            "PT3Q" => Expect::Request(1).verify(grant, 9, record).is_ok(),
            "PT3R" => Expect::Release(1).verify(grant, 11, record).is_ok(),
            _ => unreachable!(),
        };
        assert!(accepts(&bytes));
        for i in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[i] ^= 1;
            assert!(!accepts(&changed), "{tag} at byte {i}");
        }
    }
    assert!(lines.next().is_none());
}
