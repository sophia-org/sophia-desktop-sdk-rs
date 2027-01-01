//! Draft shell revision 22 on a live connection, as far as it goes: the
//! `OutputBindings` object is announced, fetched and delivered. No Sophia host
//! offers the revision yet, and nothing falls back to an older one.
//!
//! shortcut: the connection only reads. Allow submissions once the client has
//! the revision's `AllocationRequest`, `SP2D` and binding generations.
use super::FileWire;
use crate::{ShellClientError as Error, ShellClientOptions, ShellConnection, wire::Inbound};
use sophia_shell_protocol::{
    ContentGrant, ContentLimits,
    shell_files::{ShellFileKind, ShellFileNegotiated},
    shell_r22::{OutputBindings, selection},
};

pub(super) use selection::REVISION;

pub(super) struct Bindings {
    grant: ContentGrant,
    max_bar_sources: u32,
    last: Option<Read>,
}

/// The newest publication that was read.
#[derive(Clone, Copy)]
struct Read {
    qid: u64,
    facts: u64,
    revision: u64,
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
        let state = Self {
            grant: limits.base.base.grant,
            max_bar_sources: limits.max_bar_sources.into(),
            last: None,
        };
        Ok((state, limits.base.base))
    }

    /// One whole file, opened at `qid`. A publication
    /// that was superseded is never read, so revisions may skip but not fall.
    pub(super) fn read(&mut self, file: &[u8], qid: u64) -> Result<OutputBindings, Error> {
        let value = OutputBindings::decode(file, self.max_bar_sources)?;
        if value.grant != self.grant {
            return Err(Error::Protocol("output bindings from another grant"));
        }
        let facts = value.facts_generation;
        let revision = value.bindings_revision;
        let follows = self.last.is_none_or(|last| {
            if qid == last.qid {
                (facts, revision) == (last.facts, last.revision)
            } else {
                facts >= last.facts && revision > last.revision
            }
        });
        if !follows {
            return Err(Error::Protocol("output bindings went back"));
        }
        self.last = Some(Read {
            qid,
            facts,
            revision,
        });
        Ok(value)
    }
}

impl FileWire {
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
