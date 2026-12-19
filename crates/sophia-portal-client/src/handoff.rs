//! One operation on a dedicated, attached portal stream. Retain the launch
//! relay. Opening a file also needs the directory's inspection_channel paired
//! with this stream. Never start transport discovery on this connection.
pub use crate::protocol::handoff::{Identity, Offer, Operation};
use crate::protocol::handoff::{READ_BYTES, Selection};
use sophia_9p_client::pipeline::{IoInterest, Pipeline, PipelineError, Reply};
use sophia_9p_records::{Errno, Fid, QidKind, Tag};
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum Error {
    Invalid,
    Protocol,
    Remote(Errno),
    Wire(PipelineError),
    Channel(std::io::Error),
    Deadline,
    Closed,
}

impl From<PipelineError> for Error {
    fn from(error: PipelineError) -> Self {
        Self::Wire(error)
    }
}

/// A successful result is returned once. Use positional reads on the file.
pub enum Status {
    Waiting,
    Idle,
    Offered,
    Cancelled,
    Opened(File),
    Saved(u64),
    Uri(String),
}

#[derive(Clone, Copy)]
enum Step {
    Walk,
    Open,
    Idle,
    Read,
    Held,
    Write,
    Closed,
}

pub struct Handoff {
    wire: Pipeline,
    side: Option<OwnedFd>,
    grant: u64,
    operation: Operation,
    file: Fid,
    step: Step,
    tag: Tag,
    now: Instant,
    deadline: Instant,
    offer: Option<Offer>,
    selected: Option<Selection>,
}

impl Handoff {
    pub fn start(
        mut wire: Pipeline,
        root: Fid,
        grant: u64,
        operation: Operation,
        side: Option<OwnedFd>,
        now: Instant,
        deadline: Instant,
    ) -> Result<Self, Error> {
        if grant == 0
            || deadline <= now
            || deadline.duration_since(now) > Duration::from_secs(10)
            || wire.msize() < 8192
            || !wire.is_quiescent()
            || wire.fid_count() != 1
            || !wire.owns_fid(root)
            || operation.file() != side.is_some()
        {
            return Err(Error::Invalid);
        }
        channel::check(&wire, side.as_ref())?;
        let (tag, file) = wire.walk(root, &[b"handoff-v1"])?;
        Ok(Self {
            wire,
            side,
            grant,
            operation,
            file,
            step: Step::Walk,
            tag,
            now,
            deadline,
            offer: None,
            selected: None,
        })
    }

    pub fn offer(&self) -> Option<&Offer> {
        self.offer
            .as_ref()
            .filter(|_| matches!(self.step, Step::Held))
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    fn check(&mut self, now: Instant) -> Result<(), Error> {
        if matches!(self.step, Step::Closed) {
            return Err(Error::Closed);
        }
        if now < self.now || now >= self.deadline {
            self.close();
            return Err(Error::Deadline);
        }
        self.now = now;
        Ok(())
    }

    fn close(&mut self) {
        self.side = None;
        self.step = Step::Closed;
    }

    /// Issue one read from Idle. Space EAGAIN polls with a timer.
    pub fn request(&mut self, now: Instant) -> Result<(), Error> {
        self.check(now)?;
        if !matches!(self.step, Step::Idle) {
            return Err(Error::Invalid);
        }
        self.step = Step::Closed;
        self.tag = self.wire.read(self.file, 0, READ_BYTES)?;
        self.step = Step::Read;
        Ok(())
    }

    /// Pass the identity of the displayed offer. Zero cancels. Only a save
    /// with a nonzero index takes a sealed file, borrowed through this call.
    pub fn choose(
        &mut self,
        id: Identity,
        index: u16,
        file: Option<&File>,
        now: Instant,
    ) -> Result<(), Error> {
        self.check(now)?;
        let offer = self.offer().ok_or(Error::Invalid)?;
        if offer.identity() != id
            || file.is_some() != (self.operation == Operation::Save && index != 0)
        {
            return Err(Error::Invalid);
        }
        let size = file.map(channel::size).transpose()?.unwrap_or(0);
        let selection = offer.select(index, size).map_err(|_| Error::Invalid)?;
        self.step = Step::Closed;
        if let Some(f) = file {
            let packet = selection.descriptor(size).map_err(|_| Error::Invalid)?;
            channel::send(self.side.take().ok_or(Error::Invalid)?, &packet, f)?;
        }
        self.tag = self.wire.write(self.file, 0, &selection.encode())?;
        self.selected = Some(selection);
        self.step = Step::Write;
        Ok(())
    }

    /// On a terminal result drop the client. Its connection is single-use.
    pub fn poll(&mut self, now: Instant) -> Result<Status, Error> {
        self.check(now)?;
        self.advance().inspect_err(|_| self.close())
    }

    fn advance(&mut self) -> Result<Status, Error> {
        self.wire.poll()?;
        let Some((tag, reply)) = self.wire.take_reply() else {
            return Ok(match self.step {
                Step::Idle => Status::Idle,
                Step::Held => Status::Offered,
                _ => Status::Waiting,
            });
        };
        if tag != self.tag {
            return Err(Error::Protocol);
        }
        match (self.step, reply) {
            (Step::Walk, Reply::Walk(qids)) if qids.len() == 1 && qids[0].kind == QidKind::File => {
                self.tag = self.wire.lopen(self.file, 2)?;
                self.step = Step::Open;
                return Ok(Status::Waiting);
            }
            (Step::Open, Reply::Lopen { qid, iounit })
                if qid.kind == QidKind::File && (iounit == 0 || iounit >= READ_BYTES) => {}
            (Step::Read, Reply::Error(Errno::EAGAIN)) => {}
            (Step::Read, Reply::Read(b)) => {
                if let Some(selected) = self.selected {
                    self.step = Step::Closed;
                    let (size, uri) = selected.decode_receipt(&b).map_err(|_| Error::Protocol)?;
                    return match self.operation {
                        Operation::Open => {
                            let packet = selected.descriptor(size).map_err(|_| Error::Protocol)?;
                            let f = channel::receive(
                                self.side.take().ok_or(Error::Protocol)?,
                                &packet,
                            )?;
                            if channel::size(&f)? != size {
                                return Err(Error::Protocol);
                            }
                            Ok(Status::Opened(f))
                        }
                        Operation::Save => Ok(Status::Saved(size)),
                        _ => Ok(Status::Uri(
                            str::from_utf8(uri).map_err(|_| Error::Protocol)?.to_owned(),
                        )),
                    };
                }
                self.offer = Some(
                    Offer::decode(&b, self.operation, self.grant).map_err(|_| Error::Protocol)?,
                );
                self.step = Step::Held;
                return Ok(Status::Offered);
            }
            (Step::Write, Reply::Write(40)) => {
                if self.selected.is_some_and(|s| s.index() == 0) {
                    self.close();
                    return Ok(Status::Cancelled);
                }
            }
            (_, Reply::Error(e)) => return Err(Error::Remote(e)),
            _ => return Err(Error::Protocol),
        }
        self.step = Step::Idle;
        Ok(Status::Idle)
    }

    pub fn io_interest(&self) -> Result<IoInterest, Error> {
        if matches!(self.step, Step::Closed) {
            return Err(Error::Closed);
        }
        Ok(self.wire.io_interest()?)
    }
}

impl AsFd for Handoff {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.wire.as_fd()
    }
}

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_has_atomic = "64"
))]
mod channel {
    use super::*;
    use crate::protocol::handoff::MAX_FILE;
    use rustix::fs::{SealFlags, fcntl_get_seals};
    use sophia_ring_transport::{local::same_peer, packet};

    pub fn check(wire: &Pipeline, side: Option<&OwnedFd>) -> Result<(), Error> {
        if wire.uses_control_ring() || wire.control_deadline().is_some() {
            return Err(Error::Invalid);
        }
        if let Some(side) = side {
            same_peer(wire.as_fd(), side.as_fd()).map_err(Error::Channel)?;
        }
        Ok(())
    }
    pub fn size(file: &File) -> Result<u64, Error> {
        let required = SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL;
        if !fcntl_get_seals(file).is_ok_and(|s| s.contains(required)) {
            return Err(Error::Invalid);
        }
        let meta = file.metadata().map_err(Error::Channel)?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return Err(Error::Invalid);
        }
        Ok(meta.len())
    }
    pub fn send(side: OwnedFd, packet: &[u8; 40], file: &File) -> Result<(), Error> {
        packet::send_file(side.as_fd(), packet, file).map_err(Error::Channel)
    }
    pub fn receive(side: OwnedFd, packet: &[u8; 40]) -> Result<File, Error> {
        packet::receive_file(side.as_fd(), packet).map_err(Error::Channel)
    }
}

#[cfg(not(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_has_atomic = "64"
)))]
mod channel {
    use super::*;
    pub fn check(_: &Pipeline, side: Option<&OwnedFd>) -> Result<(), Error> {
        if side.is_some() {
            Err(Error::Invalid)
        } else {
            Ok(())
        }
    }
    pub fn size(_: &File) -> Result<u64, Error> {
        Err(Error::Invalid)
    }
    pub fn send(_: OwnedFd, _: &[u8; 40], _: &File) -> Result<(), Error> {
        Err(Error::Invalid)
    }
    pub fn receive(_: OwnedFd, _: &[u8; 40]) -> Result<File, Error> {
        Err(Error::Invalid)
    }
}
