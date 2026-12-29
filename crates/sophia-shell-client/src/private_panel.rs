//! Private Linux PT3 interoperability trial. One supplied bar grant, one fixed
//! allocation and one whole-image offer at a time. No role discovery or fallback.
//! Each operation consumes the owner so a refusal closes both transports.
//!
//! The private Session fixture at Sophia 132b02ee1 supplies both paths and
//! equal epochs. Ordinary records reuse the revision 8 subset under an exact
//! revision 16 negotiation. This profile cannot enable a host or a public
//! role revision. Its blocking calls belong on a dedicated test thread.
//! A successful draw returns source custody. Only collect confirms all
//! destination returns. Neither is evidence of presentation or kernel release.
use sophia_9p_records::Fid;
use sophia_shell_protocol::{shell_files::*, *};
use std::{
    io::Write,
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};
mod wire;
use wire::Wire;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const WAIT: Duration = Duration::from_secs(5);
const WIDTH: u32 = 1920;
const HEIGHT: u32 = 24;
/// One tightly packed 1920 by 24 image.
pub const FRAME_BYTES: usize = (WIDTH * HEIGHT * 4) as usize;
const OUTPUT: ContentOutputId = ContentOutputId {
    id: 1,
    generation: 1,
};
const ALLOCATION: ContentAllocationId = ContentAllocationId {
    id: 1,
    generation: 1,
};

fn check(ok: bool, why: &'static str) -> Result<()> {
    if ok { Ok(()) } else { Err(why.into()) }
}
fn codec(e: impl std::fmt::Debug) -> String {
    format!("PT3 shell codec: {e:?}")
}
fn resource(id: u64) -> ContentResourceId {
    ContentResourceId { id, generation: 1 }
}
fn header(epoch: u64, submission_id: u64, kind: ShellFileKind) -> ShellFileHeader {
    ShellFileHeader {
        kind,
        connection_epoch: epoch,
        submission_id,
        sequence: 0,
    }
}
fn transaction(id: u64, record: ShellContentRecord) -> ShellFileTransactionRecord {
    ShellFileTransactionRecord {
        transaction: TransactionId::from_raw(1_000_000 + id),
        record,
    }
}

fn packet(magic: &[u8; 4], words: &[u64], ints: &[u32]) -> Vec<u8> {
    let len = 8 + 8 * words.len() + 4 * ints.len();
    let mut out = Vec::with_capacity(len);
    out.extend(magic);
    out.extend((len as u32).to_le_bytes());
    for w in words {
        out.extend(w.to_le_bytes());
    }
    for i in ints {
        out.extend(i.to_le_bytes());
    }
    out
}

fn discovery(e: u64) -> Vec<u8> {
    packet(
        b"PT3D",
        &[e, e, e, 1, 1, 1, 1, 1, WIDTH.into(), HEIGHT.into()],
        &[],
    )
}

fn offer(e: u64, n: u64) -> Vec<u8> {
    packet(
        b"PT3O",
        &[e, e, e, n, n, 1, 1, 1, 1, 1, 1],
        &[WIDTH, HEIGHT, WIDTH * 4, 1, 0, 0, WIDTH, HEIGHT],
    )
}

#[derive(Clone, Copy)]
enum Expect {
    Submitted(ShellFileHeader),
    Welcome,
    Allocation,
    Request(u64),
    Status(u64),
    Release(u64),
    Returns,
}

impl Expect {
    fn verify(self, grant: ContentGrant, sequence: u64, b: &[u8]) -> Result<()> {
        let e = grant.connection_epoch;
        let ok = match self {
            Self::Submitted(h) => {
                decode_shell_file_submitted_at_revision(b, 8).map_err(codec)?
                    == ShellFileSubmitted {
                        submission_id: h.submission_id,
                        candidate_kind: h.kind,
                    }
            }
            Self::Welcome => {
                let w = decode_shell_file_negotiated(b).map_err(codec)?.welcome;
                (w.connection_epoch, w.selected_revision, w.capabilities) == (e, 16, 0x0200_0783)
            }
            Self::Allocation => {
                let a = decode_shell_file_allocation_result(b).map_err(codec)?;
                let ShellContentRecord::AllocationResult(r) = a.record else {
                    return Err("allocation".into());
                };
                a.transaction.raw() == 1_000_002
                    && r.grant == grant
                    && r.allocation_request_id == 1
                    && (r.status, r.reason) == (1, 0)
                    && r.output == OUTPUT
                    && r.allocation == ALLOCATION
                    && r.pixel
                        == ContentPixelRect {
                            x: 0,
                            y: 0,
                            width: WIDTH,
                            height: HEIGHT,
                        }
                    && (r.scale_generation, r.scale_numerator, r.scale_denominator) == (1, 1, 1)
            }
            // No server-controlled arithmetic. The only legal request is
            // the exact full rectangle, length and zero reserved fields.
            Self::Request(n) => {
                b == packet(
                    b"PT3Q",
                    &[e, e, e, sequence, n, n, 1],
                    &[0, 0, WIDTH, HEIGHT, FRAME_BYTES as u32, 0, 0, 0],
                )
            }
            Self::Status(n) => {
                decode_shell_file_resource_status(b).map_err(codec)?
                    == ShellFileTransactionRecord {
                        transaction: TransactionId::from_raw(n),
                        record: ShellContentRecord::ResourceStatus(ContentResourceStatus {
                            grant,
                            resource: resource(n),
                            status: 2,
                            reason: 0,
                            next_ordinal: 0,
                            admitted_bytes: FRAME_BYTES as u64,
                        }),
                    }
            }
            Self::Release(n) => {
                b == packet(b"PT3R", &[e, e, e, sequence, n, n, 1, 0, 0, 0, 0], &[])
            }
            Self::Returns => false,
        };
        check(ok, "unexpected PT3 event or identity")
    }
}

struct Journal {
    wire: Wire,
    grant: ContentGrant,
    sequence: u64,
    retired: u64,
    returned: u64,
}

impl Journal {
    fn expect(&mut self, expected: Expect) -> Result<()> {
        let epoch = self.grant.connection_epoch;
        loop {
            let bytes = self.wire.next()?;
            self.sequence += 1;
            let kind = if bytes.starts_with(b"PT3") {
                None
            } else {
                let h = decode_shell_file_record(&bytes, ShellFileClass::Event)
                    .map_err(codec)?
                    .header;
                check(
                    (h.connection_epoch, h.sequence) == (epoch, self.sequence),
                    "event identity",
                )?;
                Some(h.kind)
            };
            let done = match kind {
                Some(ShellFileKind::ObjectPublished) => {
                    decode_shell_file_object_published(&bytes).map_err(codec)?;
                    false
                }
                Some(ShellFileKind::ResourceReleased) => {
                    let n = self.returned + 1;
                    let r = decode_shell_file_resource_released(&bytes).map_err(codec)?;
                    check(
                        n <= self.retired
                            && r == transaction(
                                n + 2,
                                ShellContentRecord::ResourceReleased(ContentResourceReleased {
                                    grant: self.grant,
                                    resource: resource(n),
                                    reason: 0,
                                }),
                            ),
                        "unexpected resource return",
                    )?;
                    self.returned = n;
                    matches!(expected, Expect::Returns) && self.retired == n
                }
                _ => {
                    expected.verify(self.grant, self.sequence, &bytes)?;
                    true
                }
            };
            self.wire.acknowledge(epoch, self.sequence)?;
            if done {
                return Ok(());
            }
        }
    }

    fn submit(&mut self, h: ShellFileHeader, body: Vec<u8>) -> Result<()> {
        let tx = self.wire.stage(h, &body)?;
        self.expect(Expect::Submitted(h))?;
        self.wire.clear(tx)
    }
}

/// Drop to cancel. An incomplete operation cannot be resumed or replayed.
pub struct Panel {
    journal: Journal,
    control: Fid,
    stream: UnixStream,
}

impl Panel {
    /// The caller supplies a trusted test role path and equal connection and grant epochs.
    pub fn connect(path: &Path, epoch: u64) -> Result<Self> {
        check(
            path.is_absolute() && path.file_name().is_some() && epoch != 0,
            "role path or epoch",
        )?;
        let grant = ContentGrant {
            connection_epoch: epoch,
            content_grant_epoch: epoch,
        };
        let mut journal = Journal {
            wire: Wire::connect(path)?,
            grant,
            sequence: 0,
            retired: 0,
            returned: 0,
        };
        let h = header(epoch, 1, ShellFileKind::Negotiate);
        let hello = ShellV1ClientHello {
            minimum_revision: 16,
            maximum_revision: 16,
            required_capabilities: 0x0200_0781,
        };
        journal.submit(h, encode_shell_file_negotiate(h, hello).map_err(codec)?)?;
        journal.expect(Expect::Welcome)?;
        let stream = journal.wire.stream(path)?;
        let h = header(epoch, 2, ShellFileKind::AllocationRequest);
        let request = ContentAllocationRequest {
            grant,
            output: OUTPUT,
            allocation_request_id: 1,
            operation: 1,
            role: 1,
            edge: 1,
            prior: Default::default(),
            parent: Default::default(),
            parent_presentation_epoch: 0,
            anchor_parent_rect: Default::default(),
            desired_width: WIDTH,
            desired_height: HEIGHT,
            margins: Default::default(),
        };
        journal.submit(
            h,
            encode_shell_file_allocation_request(
                h,
                transaction(2, ShellContentRecord::AllocationRequest(request)),
            )
            .map_err(codec)?,
        )?;
        journal.expect(Expect::Allocation)?;
        let control = journal.wire.control()?;
        check(
            journal.wire.discover(control)? == discovery(epoch),
            "discovery",
        )?;
        Ok(Self {
            journal,
            control,
            stream,
        })
    }

    /// Returns only after producer release and acknowledgement of retirement.
    /// The destination may still have a reader.
    pub fn draw(mut self, pixels: &[u8]) -> Result<Self> {
        check(pixels.len() == FRAME_BYTES, "frame length")?;
        let j = &mut self.journal;
        let epoch = j.grant.connection_epoch;
        let n = j.retired + 1;
        check(n <= u32::MAX as u64, "frame limit")?;
        j.wire.until = Instant::now() + WAIT;
        j.wire.write(self.control, &offer(epoch, n))?;
        j.expect(Expect::Request(n))?;
        send(&mut self.stream, n, pixels, j.wire.until)?;
        j.expect(Expect::Status(n))?;
        j.expect(Expect::Release(n))?;
        let h = header(epoch, n + 2, ShellFileKind::ResourceRetire);
        let retire = ShellContentRecord::ResourceRetire(ContentResourceRetire {
            grant: j.grant,
            resource: resource(n),
        });
        j.submit(
            h,
            encode_shell_file_resource_retire(h, &transaction(n + 2, retire)).map_err(codec)?,
        )?;
        j.retired = n;
        Ok(self)
    }

    /// Wait for the independent resource returns. Keep the grant alive until drop.
    pub fn collect(mut self) -> Result<Self> {
        let j = &mut self.journal;
        j.wire.until = Instant::now() + WAIT;
        if j.returned < j.retired {
            j.expect(Expect::Returns)?;
        }
        check(j.wire.batch_finished(), "trailing event after final return")?;
        Ok(self)
    }
}

fn send(stream: &mut UnixStream, n: u64, pixels: &[u8], until: Instant) -> Result<()> {
    for mut data in [
        &n.to_le_bytes()[..],
        &(FRAME_BYTES as u64).to_le_bytes(),
        pixels,
    ] {
        while !data.is_empty() {
            let left = until
                .checked_duration_since(Instant::now())
                .ok_or("stream deadline")?;
            stream.set_write_timeout(Some(left))?;
            let sent = stream.write(data)?;
            check(sent > 0, "short transfer")?;
            data = &data[sent..];
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/support/private_panel.rs"]
mod tests;
