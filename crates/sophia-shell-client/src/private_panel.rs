//! Opt-in Linux ST1 bar producer for shell revision 18. The caller supplies
//! one role path and equal epochs. One full image can be in flight at a time.
//! Ordinary records reuse the revision 8 subset. Only explicit retained mode
//! adds base SFT record layouts. Neither mode permits fallback.
//!
//! Use a dedicated thread for these blocking operations. A failed operation
//! consumes the owner and closes both sockets. Draw returns source custody.
//! Collect confirms all destination returns. Neither proves presentation.
use sophia_9p_records::Fid;
use sophia_shell_protocol::{shell_files::*, *};
use std::{
    io::Write,
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};
mod frames;
mod wire;
use wire::Wire;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const WAIT: Duration = Duration::from_secs(5);
const HELLO: ShellV1ClientHello = ShellV1ClientHello {
    minimum_revision: 18,
    maximum_revision: 18,
    required_capabilities: 0x0800_0781,
};
/// The two choices are exact revision 18 profiles.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Retire each upload immediately.
    Transfers,
    /// Present two retained scenes and retire only the predecessor.
    RetainedPair,
}

impl Mode {
    fn hello(self) -> ShellV1ClientHello {
        let mut hello = HELLO;
        if self == Self::RetainedPair {
            hello.required_capabilities |= SHELL_FRAME_CAPABILITY;
        }
        hello
    }
    fn check_return(self, grant: ContentGrant, n: u64, retired: u64, bytes: &[u8]) -> Result<()> {
        let id = match self {
            Self::Transfers => n + 2,
            Self::RetainedPair => 6,
        };
        let expected = transaction(
            id,
            ShellContentRecord::ResourceReleased(ContentResourceReleased {
                grant,
                resource: resource(n),
                reason: 0,
            }),
        );
        check(
            n <= retired && decode_shell_file_resource_released(bytes).map_err(codec)? == expected,
            "unexpected resource return",
        )
    }
}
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
    format!("ST1 shell codec: {e:?}")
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
        b"ST1D",
        &[e, e, e, 1, 1, 1, 1, 1, WIDTH.into(), HEIGHT.into()],
        &[],
    )
}

fn offer(e: u64, n: u64) -> Vec<u8> {
    packet(
        b"ST1O",
        &[e, e, e, n, n, 1, 1, 1, 1, 1, 1],
        &[WIDTH, HEIGHT, WIDTH * 4, 1, 0, 0, WIDTH, HEIGHT],
    )
}

#[derive(Clone, Copy)]
enum Expect {
    Submitted(ShellFileHeader),
    Welcome(Mode),
    Frame(frames::Notice),
    Allocation,
    Request(u64),
    Status(u64),
    Release(u64),
    Returns,
}

impl Expect {
    // Only frame requests and their notices use the base SFT layout.
    // In particular, ST1 negotiation itself always uses the ordinary codec.
    fn layout(self) -> u16 {
        match self {
            Self::Frame(_)
            | Self::Submitted(ShellFileHeader {
                kind:
                    ShellFileKind::FrameStreamOpen
                    | ShellFileKind::FrameCommit
                    | ShellFileKind::FrameStreamClose,
                ..
            }) => SHELL_FRAME_REVISION,
            _ => 8,
        }
    }

    fn verify(self, grant: ContentGrant, sequence: u64, b: &[u8]) -> Result<()> {
        let e = grant.connection_epoch;
        let ok = match self {
            Self::Submitted(h) => {
                decode_shell_file_submitted_at_revision(b, self.layout()).map_err(codec)?
                    == ShellFileSubmitted {
                        submission_id: h.submission_id,
                        candidate_kind: h.kind,
                    }
            }
            Self::Frame(notice) => notice.matches(grant, b)?,
            Self::Welcome(mode) => {
                let w = decode_shell_file_negotiated(b).map_err(codec)?.welcome;
                (w.connection_epoch, w.selected_revision, w.capabilities)
                    == (e, 18, mode.hello().required_capabilities | 2)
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
                    b"ST1Q",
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
                b == packet(b"ST1R", &[e, e, e, sequence, n, n, 1, 0, 0, 0, 0], &[])
            }
            Self::Returns => false,
        };
        check(ok, "unexpected ST1 event or identity")
    }
}

struct Journal {
    wire: Wire,
    grant: ContentGrant,
    sequence: u64,
    mode: Mode,
    drawn: u64,
    retired: u64,
    returned: u64,
}

impl Journal {
    fn expect(&mut self, expected: Expect) -> Result<()> {
        let epoch = self.grant.connection_epoch;
        loop {
            let bytes = self.wire.next()?;
            self.sequence += 1;
            let kind = if bytes.starts_with(b"ST1") {
                None
            } else {
                let h = decode_shell_file_record_at_revision(
                    &bytes,
                    ShellFileClass::Event,
                    expected.layout(),
                )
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
                    self.mode
                        .check_return(self.grant, n, self.retired, &bytes)?;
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
        Self::connect_with_mode(path, epoch, Mode::Transfers)
    }

    /// Select a single profile before authentication. A mismatch closes the connection.
    pub fn connect_with_mode(path: &Path, epoch: u64, mode: Mode) -> Result<Self> {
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
            mode,
            drawn: 0,
            retired: 0,
            returned: 0,
        };
        let h = header(epoch, 1, ShellFileKind::Negotiate);
        journal.submit(
            h,
            encode_shell_file_negotiate(h, mode.hello()).map_err(codec)?,
        )?;
        journal.expect(Expect::Welcome(mode))?;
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

    /// Wait for source release, then either submit retirement or present the retained scene.
    /// The destination may still have a reader.
    pub fn draw(mut self, pixels: &[u8]) -> Result<Self> {
        check(pixels.len() == FRAME_BYTES, "frame length")?;
        let j = &mut self.journal;
        let epoch = j.grant.connection_epoch;
        let n = j.drawn + 1;
        check(
            j.mode != Mode::RetainedPair || n <= 2,
            "two retained frames only",
        )?;
        check(n <= u32::MAX as u64, "frame limit")?;
        j.wire.until = Instant::now() + WAIT;
        j.wire.write(self.control, &offer(epoch, n))?;
        j.expect(Expect::Request(n))?;
        send(&mut self.stream, n, pixels, j.wire.until)?;
        j.expect(Expect::Status(n))?;
        j.expect(Expect::Release(n))?;
        j.drawn = n;
        if j.mode == Mode::RetainedPair {
            j.present(n)?;
            return Ok(self);
        }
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

    /// Wait for all retirements. In retained mode the second image stays live until drop.
    pub fn collect(mut self) -> Result<Self> {
        let j = &mut self.journal;
        j.wire.until = Instant::now() + WAIT;
        check(
            j.mode != Mode::RetainedPair || j.drawn == 2,
            "incomplete retained pair",
        )?;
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
