//! Draft shell revision 22 on a live connection, as far as it goes: the
//! `OutputBindings` object is announced, fetched and delivered, and `SP2D` is
//! read after it. No Sophia host offers the revision yet, and nothing falls back
//! to an older one.
//!
//! shortcut: the connection only reads. Allow submissions once a result is
//! matched to its request.
use super::{FileWire, O_RDWR, opening::Opening};
use crate::{ShellClientError as Error, ShellClientOptions, ShellConnection, wire::Inbound};
use sophia_9p_client::pipeline::Reply;
use sophia_9p_records::{Fid, Tag};
use sophia_shell_protocol::{
    ContentLimits,
    shell_files::{ShellFileKind, ShellFileNegotiated},
    shell_r22::{
        OutputBindings,
        client::{Client, Ended, File, Pin},
        discovery::MAX_DISCOVERY_BYTES,
        selection,
    },
};

pub(super) use selection::REVISION;

pub(super) struct Bindings {
    pub(super) max_bar_sources: u32,
    client: Client,
    /// Of the one file that is being fetched, with the qid asked for.
    pin: Option<(u64, Pin)>,
    /// The qid of the last `OutputBindings` read.
    read: Option<u64>,
    /// `SP2D` has to be read, once more than what is under way.
    due: bool,
    pull: Pull,
}

/// `pixel-pull-v1`. It is opened for the first read and stays open.
enum Pull {
    Closed,
    Opening(Opening),
    Open(Fid),
    Reading(Fid, Tag),
}

fn file(feed: ShellFileKind) -> Option<File> {
    match feed {
        ShellFileKind::Outputs => Some(File::Outputs),
        ShellFileKind::OutputBindings => Some(File::OutputBindings),
        _ => None,
    }
}

fn refused(ended: Ended) -> Error {
    match ended {
        Ended::Malformed(error) => error.into(),
        Ended::Foreign => Error::Protocol("files or targets from another grant"),
        Ended::WentBack => Error::Protocol("outputs or bindings went back"),
        Ended::Contradicts => Error::Protocol("files or targets contradict"),
    }
}

pub(super) fn offered(options: &ShellClientOptions) -> bool {
    options.required_capabilities & selection::MULTI_OUTPUT_BAR != 0
}

pub(super) fn validate_offer(options: &ShellClientOptions, role: &str) -> Result<(), Error> {
    if role != "bar" || *options != ShellClientOptions::panel_outputs(options.handshake_timeout) {
        return Err(Error::MissingCapability);
    }
    Ok(())
}

pub(super) fn validate_negotiated(
    options: &ShellClientOptions,
    reply: &ShellFileNegotiated,
) -> Result<(), Error> {
    if reply.welcome.selected_revision != REVISION {
        return Err(Error::UnsupportedRevision);
    }
    let accepted = selection::offer(options.required_capabilities & !selection::BASE)
        .is_some_and(|offer| selection::accepts(offer, reply));
    accepted.then_some(()).ok_or(Error::MissingCapability)
}

impl Bindings {
    pub(super) fn new(limits: &[u8]) -> Result<(Self, ContentLimits), Error> {
        let limits = selection::Limits::decode(limits, 0)?;
        // The pull profile numbers its one channel by the content grant.
        let channel = limits.base.base.grant.content_grant_epoch;
        let client = Client::new(&limits, channel).ok_or(Error::Protocol("bar sources"))?;
        let state = Self {
            max_bar_sources: limits.max_bar_sources.into(),
            client,
            pin: None,
            read: None,
            due: false,
            pull: Pull::Closed,
        };
        Ok((state, limits.base.base))
    }

    /// One whole `ObjectPublished` event, before anything else is done with it.
    pub(super) fn announced(&mut self, event: &[u8]) -> Result<(), Error> {
        self.client.announced(event).map_err(refused)
    }

    /// The open of `feed` is being sent, and `qid` is the one asked for.
    pub(super) fn opening(&mut self, feed: ShellFileKind, qid: u64) {
        self.pin = file(feed).map(|file| (qid, self.client.opened(file, qid)));
    }

    /// The whole file behind that open, before it is delivered. Other feeds are
    /// not judged here.
    pub(super) fn read(&mut self, feed: ShellFileKind, bytes: &[u8]) -> Result<(), Error> {
        if file(feed).is_none() {
            return Ok(());
        }
        let (qid, pin) = self.pin.take().ok_or(Error::Protocol("no open to read"))?;
        self.client.read(pin, bytes).map_err(refused)?;
        if feed == ShellFileKind::OutputBindings && self.read.replace(qid) != Some(qid) {
            self.due = true;
        }
        Ok(())
    }

    pub(super) fn ended(&self) -> bool {
        self.client.ended().is_some()
    }
}

impl FileWire {
    /// Any event that is received and not handled, even a part of one, may be a
    /// newer announcement. One that the caller has not consumed waits as well.
    pub(crate) fn may_ask_for_bar(&self, binding_generation: u64) -> bool {
        self.io_interest().is_ok()
            && self.event_buf.is_empty()
            && self.retained_event.is_none()
            && self.bindings.as_ref().is_some_and(|bindings| {
                matches!(bindings.pull, Pull::Open(_))
                    && bindings.client.may_ask(binding_generation)
            })
    }

    /// One `SP2D` read at a time.
    pub(super) fn drive_discovery(&mut self) -> Result<bool, Error> {
        let Some(bindings) = self.bindings.as_mut().filter(|bindings| bindings.due) else {
            return Ok(false);
        };
        bindings.pull = match bindings.pull {
            Pull::Closed => Pull::Opening(Opening::start(
                &mut self.pipeline,
                self.root,
                &[b"pixel-pull-v1"],
                O_RDWR,
            )?),
            Pull::Open(fid) => {
                bindings.due = false;
                let count = MAX_DISCOVERY_BYTES as u32;
                Pull::Reading(fid, self.pipeline.read(fid, 0, count)?)
            }
            Pull::Opening(_) | Pull::Reading(..) => return Ok(false),
        };
        Ok(true)
    }

    pub(super) fn on_discovery_reply(&mut self, tag: Tag, reply: &Reply) -> Result<bool, Error> {
        let Some(bindings) = &mut self.bindings else {
            return Ok(false);
        };
        match &mut bindings.pull {
            Pull::Opening(opening) => {
                let Some(ready) = opening.receive(&mut self.pipeline, tag, reply)? else {
                    return Ok(false);
                };
                // A record is read whole or not at all.
                if let Reply::Lopen { iounit, .. } = reply
                    && (1..MAX_DISCOVERY_BYTES as u32).contains(iounit)
                {
                    return Err(Error::Protocol("pixel-pull-v1 iounit"));
                }
                if ready {
                    bindings.pull = Pull::Open(opening.fid);
                }
            }
            Pull::Reading(fid, read) if *read == tag => {
                let Reply::Read(bytes) = reply else {
                    return Err(Error::Protocol("discovery read refused"));
                };
                bindings.client.discovered(bytes).map_err(refused)?;
                bindings.pull = Pull::Open(*fid);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Every other event belongs to a request that this connection cannot make.
    pub(super) fn check_bindings_event(&self, kind: ShellFileKind) -> Result<(), Error> {
        if self.bindings.is_some()
            && !matches!(
                kind,
                ShellFileKind::Submitted | ShellFileKind::Refused | ShellFileKind::ObjectPublished
            )
        {
            return Err(Error::Protocol("unexpected event kind"));
        }
        Ok(())
    }

    pub(super) fn refuse_submission(&self) -> Result<(), Error> {
        if self.bindings.is_some() {
            return Err(Error::UnsupportedOnWire);
        }
        Ok(())
    }
}

impl ShellClientOptions {
    /// Exact draft revision 22 offer for a protected bar on several outputs,
    /// with no optional extension. Use [`ShellConnection::from_attached`]:
    /// [`Connecting`](crate::Connecting) refuses it. The connection reads
    /// snapshots and refuses every submission.
    pub const fn panel_outputs(handshake_timeout: std::time::Duration) -> Self {
        Self {
            minimum_revision: REVISION,
            maximum_revision: REVISION,
            required_capabilities: selection::BASE,
            handshake_timeout,
        }
    }
}

impl ShellConnection {
    /// Whether a bar could be asked for on this binding now: every event that
    /// was received is handled, the newest `Outputs` and `OutputBindings` are
    /// read and agree, `SP2D` is read after them, and the binding is Bound. This
    /// connection cannot send the request yet.
    pub fn may_ask_for_bar(&self, binding_generation: u64) -> bool {
        self.wire.may_ask_for_bar(binding_generation)
    }

    /// The newest `OutputBindings` not taken yet, without socket I/O. It may
    /// name other facts than the last `Outputs` taken: compare
    /// `facts_generation` before using the two together.
    ///
    /// # Errors
    /// `PeerClosed` once the connection has ended and nothing is buffered.
    pub fn take_output_bindings(&mut self) -> Result<Option<OutputBindings>, Error> {
        let at = self
            .inbox
            .iter()
            .position(|item| matches!(item, Inbound::OutputBindings(_)));
        match at.and_then(|index| self.inbox.remove(index)) {
            Some(Inbound::OutputBindings(value)) => Ok(Some(value)),
            _ if self.wire.peer_closed() => Err(Error::PeerClosed),
            _ => Ok(None),
        }
    }
}
