use sophia_application_client::pixels::{Configure, Error, Producer, Settings, SlotView};
use sophia_application_client::pixels::{Grant, Request, Returned};
use sophia_shell_protocol::pixel_ring::{Family, Role, v2};
use std::sync::atomic::{AtomicU64, Ordering};
fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}
fn make_grant(conn: u64) -> Grant {
    let mut channel = vec![0; 160];
    channel[0..4].copy_from_slice(b"SAW1");
    channel[4] = 1;
    for (i, v) in [1u64, conn, 102, 103, 33177600, 268435456]
        .into_iter()
        .enumerate()
    {
        channel[8 + i * 8..16 + i * 8].copy_from_slice(&v.to_le_bytes())
    }
    for (i, v) in [3840u32, 2160, 2, 500, 2000, 1].into_iter().enumerate() {
        channel[56 + i * 4..60 + i * 4].copy_from_slice(&v.to_le_bytes())
    }
    channel[80] = b'p';
    let mut ready = vec![0; 160];
    ready[0..4].copy_from_slice(b"SAW1");
    ready[4] = 2;
    ready[8] = 2;
    ready[16] = 103;
    Settings::accept_stall_and_session_loss_v2(&channel)
        .unwrap()
        .ready(&ready)
        .unwrap()
}
fn grant() -> Grant {
    make_grant(101)
}
fn other_grant() -> Grant {
    make_grant(102)
}
fn config_y() -> Configure {
    Configure {
        window: 162,
        serial: 11,
        width: 320,
        height: 240,
        scale: 120,
    }
}

fn rows(name: &str) -> Vec<Vec<u8>> {
    let mut v = vec![vec![]];
    for line in include_str!("handoff.tsv").lines().skip(1) {
        let row: Vec<_> = line.split('\t').collect();
        if row[0] != name {
            continue;
        }
        assert_eq!(row[1].parse::<usize>().unwrap(), v.len());
        if row[13] == "-" {
            assert_eq!(row[3], "store");
            v.push(vec![]);
            continue;
        }
        let b = unhex(row[13]);
        let family = match &b[4..8] {
            b"PXC2" => Family::Control,
            b"PXE2" => Family::Event,
            b"PXF2" => Family::Source,
            _ if b.len() == 160 => Family::Channel,
            _ => Family::Frames,
        };
        let rec = v2::Record::decode(Role::Application, family, &b).unwrap();
        assert_eq!(rec.encode(), b);
        v.push(b)
    }
    assert!(v.len() > 5);
    v
}
fn request(g: &Grant, i: u64) -> Request {
    g.request_growth(
        Configure {
            window: 161,
            serial: 11 + i,
            width: 540,
            height: 352,
            scale: if i == 0 { 120 } else { 180 },
        },
        7 + i,
        2,
    )
    .unwrap()
}
fn fresh(g: &Grant, rows: &[Vec<u8>], i: u64) -> Producer {
    let (q, grant, source, mapped, ready) = if i == 0 {
        (1, 2, 3, 4, 5)
    } else {
        (8, 10, 9, 12, 15)
    };
    let req = request(g, i);
    assert_eq!(req.encode(), rows[q]);
    let bound = req.bind(&rows[grant], &rows[source]).unwrap();
    let n = bound.layout().source_bytes();
    let (wait, wire) = bound.mapped(n).unwrap();
    assert_eq!(wire, rows[mapped]);
    wait.ready(&rows[ready]).unwrap()
}
struct Memory {
    word: AtomicU64,
    pixels: Vec<u8>,
}
impl Memory {
    fn new(n: usize) -> Self {
        Self {
            word: AtomicU64::new(0),
            pixels: vec![0; n],
        }
    }
    fn view(&mut self) -> SlotView<'_> {
        SlotView {
            offset: self.pixels.len() as u64 + 4096,
            word: &self.word,
            pixels: &mut self.pixels,
        }
    }
    fn frame(&mut self, p: &mut Producer, id: u64, expected: &[u8]) {
        let record = p
            .draw(1, id, self.view(), |bytes| {
                bytes.fill(3);
                true
            })
            .unwrap();
        assert_eq!(record.encode(), expected)
    }
}
#[test]
fn handoff_keeps_one_frame_sequence_and_separate_slot_leases() {
    let v = rows("cross");
    let g = grant();
    let mut a = fresh(&g, &v, 0);
    let mut ma = Memory::new(1_044_480);
    ma.frame(&mut a, 13, &v[6]);
    a.receipt(&v[7]).unwrap();
    let mut b = fresh(&g, &v, 1);
    a.replace_by(&mut b).unwrap();
    assert!(!a.free(0));
    let mut mb = Memory::new(2_093_056);
    assert!(b.draw(1, 13, mb.view(), |_| true).is_err());
    mb.frame(&mut b, 14, &v[17]);
    assert_eq!(a.begin_return().unwrap(), v[18]);
    let mut kept = a.finish_return(&v[19]).unwrap();
    for (i, record) in v.iter().enumerate().take(28).skip(20) {
        let mut bts = record.clone();
        if i == 21 {
            bts[8] = 2;
            assert_eq!(a.receipt_pair(&mut b, &bts), Err(Error::Stale));
        }
        let result = a.receipt_pair(&mut b, record);
        if (22..=24).contains(&i) {
            assert_eq!(result, Err(Error::Stale))
        } else {
            result.unwrap();
        }
        assert_eq!(b.free(1), i >= 25);
        assert!(!a.free(1));
    }

    // A smaller Configure of X takes A's mapping back after the late
    // receipts. B supplies the new frame floor, A the generation.
    let mut next = rows("reuse");
    let config = Configure {
        window: 161,
        serial: 13,
        ..config_y()
    };
    let mut claim = kept.claim(&g, config, 9, 524288).unwrap();
    next[16][56] = 6;
    next[21][56] = 7;
    next[16][64] = 9;
    next[21][64] = 9;
    claim.granted(&next[16]).unwrap();
    let mut c = claim.ready(&next[21]).unwrap();
    b.replace_by(&mut c).unwrap();
    assert!(c.draw(1, 14, ma.view(), |_| true).is_err());
    let offer = c.draw(1, 15, ma.view(), |_| true).unwrap();
    assert_eq!(offer.source.generation, 4);
}
#[test]
fn refusal_of_growth_preserves_the_original() {
    let v = rows("refuse");
    let g = grant();
    let mut a = fresh(&g, &v, 0);
    let mut m = Memory::new(1_044_480);
    m.frame(&mut a, 13, &v[6]);
    for e in &v[7..=9] {
        a.receipt(e).unwrap();
    }
    let q = request(&g, 1);
    assert_eq!(q.encode(), v[10]);
    let smaller = q.retry_exact(&v[11], 9).unwrap().unwrap();
    let mut expected = v[10].clone();
    expected[40] = 9;
    expected[64..72].copy_from_slice(&(810u64 * 528 * 4).to_le_bytes());
    assert_eq!(smaller.encode(), expected);
    m.frame(&mut a, 14, &v[12]);
    for e in &v[13..=15] {
        a.receipt(e).unwrap();
    }
}
#[test]
fn reuse_keeps_each_generation_and_never_maps_again() {
    let v = rows("reuse");
    let g = grant();
    let mut a = fresh(&g, &v, 0);
    let mut m = Memory::new(1_044_480);
    m.frame(&mut a, 13, &v[6]);
    for e in &v[7..=9] {
        a.receipt(e).unwrap();
    }
    assert!(matches!(
        a.draw(1, 14, m.view(), |_| false),
        Err(Error::Abandoned)
    ));
    assert_eq!(u64::from_le(m.word.load(Ordering::Acquire)), 3);
    // External writer finished the abandoned store before returning the source.
    m.word.store(4u64.to_le(), Ordering::Release);
    assert_eq!(a.begin_return().unwrap(), v[11]);
    let mut kept = a.finish_return(&v[12]).unwrap();
    assert!(!a.free(1));
    assert!(matches!(
        kept.claim(&g, config_y(), 7, 2_093_056),
        Err(Error::Invalid)
    ));
    let mut claim = kept.claim(&g, config_y(), 7, 524288).unwrap();
    assert!(matches!(
        kept.claim(&g, config_y(), 8, 524288),
        Err(Error::Busy)
    ));
    assert_eq!(kept.discard(), Err(Error::Busy));
    assert_eq!(claim.encode(), v[15]);
    for off in [16, 24, 32, 64, 72, 80, 112] {
        let mut bad = v[16].clone();
        bad[off] ^= 1;
        assert!(claim.granted(&bad).is_err());
    }
    claim.granted(&v[16]).unwrap();
    assert!(claim.granted(&v[16]).is_err());
    let mut c = claim.ready(&v[21]).unwrap();
    assert_eq!(c.layout().slot_extent(), 1 << 20);
    assert_eq!(v[26][56], 4);
    m.frame(&mut c, 13, &v[27]);
    assert_eq!(u64::from_le(m.word.load(Ordering::Acquire)), 6);
    for e in &v[28..=30] {
        c.receipt(e).unwrap();
    }
    let mut separate = Memory::new(1_044_480);
    let mut slot = separate.view();
    slot.offset = 0;
    assert_eq!(c.draw(0, 14, slot, |_| true).unwrap().source.generation, 2);
}
fn kept(g: &Grant, v: &[Vec<u8>]) -> Returned {
    let mut a = fresh(g, v, 0);
    assert_eq!(a.begin_return().unwrap(), v[6]);
    a.finish_return(&v[7]).unwrap()
}
#[test]
fn timeouts_restore_the_original_secure_and_discard_do_not() {
    let g = grant();
    for name in ["timeout", "secure", "discard"] {
        let v = rows(name);
        let mut q = kept(&g, &v).claim(&g, config_y(), 7, 524288).unwrap();
        assert_eq!(q.encode(), v[8]);
        q.granted(&v[9]).unwrap();
        let index = if name == "discard" {
            assert_eq!(q.discard_request().unwrap(), v[10]);
            11
        } else {
            10
        };
        let rollback = q.refused(&v[index]).unwrap();
        if name == "timeout" {
            let mut q = rollback.unwrap().claim(&g, config_y(), 8, 524288).unwrap();
            assert_eq!(q.encode(), v[11]);
            q.granted(&v[12]).unwrap();
            assert!(q.ready(&v[13]).unwrap().free(1));
        } else {
            assert!(rollback.is_none())
        }
    }
    let v = rows("discard_returned");
    assert_eq!(kept(&g, &v).discard().unwrap(), v[8]);
    let v = rows("lost");
    assert!(
        kept(&g, &v)
            .claim(&other_grant(), config_y(), 7, 524288)
            .is_err()
    );
    assert!(kept(&g, &v).claim(&g, config_y(), 7, 2_093_056).is_err());
}
