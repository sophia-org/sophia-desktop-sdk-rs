//! The optional `status` line of this attach (Sophia t257): one pinned text
//! line with the connection epoch, the selected capabilities and how many
//! unacknowledged events the server holds readable for this connection.
//!
//! The read shares nothing with the journal: it moves neither the event nor
//! the acknowledgement cursor. An older server has no such file.

use sophia_9p_client::pipeline::Reply;
use sophia_9p_records::{Errno, Fid, Tag};
use sophia_shell_protocol::shell_files::{SHELL_FILE_HEADER_BYTES, SHELL_FILE_MAX_JOURNAL_RECORDS};

use super::{FileWire, O_RDONLY};
use crate::ShellClientError;

/// The contract's ceiling for the line, final LF included.
const STATUS_BYTES: usize = 160;
/// A component journal never exceeds 1 MiB (docs/sophia-shell-files.md).
const JOURNAL_MAX_BYTES: u32 = 1 << 20;

/// What the server reported about this connection when `status` was opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellStatus {
    /// The server has no `status` file.
    Unsupported,
    /// Occupancy at the open, not remaining credit.
    Available {
        epoch: u64,
        selected_capabilities: u64,
        journal_records: u16,
        journal_bytes: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Walk,
    Open,
    Read,
}

pub(super) struct StatusFetch {
    phase: Phase,
    tag: Tag,
    fid: Fid,
    buf: Vec<u8>,
}

/// The line must be exactly what this connection negotiated: any other
/// epoch, mask, spelling or count out of the journal's bounds is refused.
pub(crate) fn parse_status(bytes: &[u8], epoch: u64, selected: u64) -> Option<ShellStatus> {
    let line = std::str::from_utf8(bytes).ok()?.strip_suffix('\n')?;
    let (_, counts) = line.split_once(" journal_records=")?;
    let (records, size) = counts.split_once(" journal_bytes=")?;
    let journal_records = records.parse::<u16>().ok()?;
    let journal_bytes = size.parse::<u32>().ok()?;
    if journal_records > SHELL_FILE_MAX_JOURNAL_RECORDS
        || journal_bytes > JOURNAL_MAX_BYTES
        || (journal_records == 0) != (journal_bytes == 0)
        || (journal_bytes as usize) < usize::from(journal_records) * SHELL_FILE_HEADER_BYTES
        || line
            != format!(
                "sophia-shell-status version=1 epoch={epoch} selected={selected} journal_records={journal_records} journal_bytes={journal_bytes}"
            )
    {
        return None;
    }
    Some(ShellStatus::Available {
        epoch,
        selected_capabilities: selected,
        journal_records,
        journal_bytes,
    })
}

impl FileWire {
    /// Queue one read of `status`. A request in flight or an untaken result
    /// refuses with `QueueSaturated` and changes nothing.
    pub(crate) fn request_status(&mut self) -> Result<(), ShellClientError> {
        if self.status_fetch.is_some() || self.status.is_some() {
            return Err(ShellClientError::QueueSaturated);
        }
        let (tag, fid) = self.pipeline.walk(self.root, &[b"status"])?;
        self.status_fetch = Some(StatusFetch {
            phase: Phase::Walk,
            tag,
            fid,
            buf: Vec::new(),
        });
        Ok(())
    }

    pub(crate) fn take_status(&mut self) -> Option<ShellStatus> {
        self.status.take()
    }

    pub(super) fn on_status_reply(
        &mut self,
        tag: Tag,
        reply: &Reply,
    ) -> Result<bool, ShellClientError> {
        let Some(fetch) = &mut self.status_fetch else {
            return Ok(false);
        };
        if fetch.tag != tag {
            return Ok(false);
        }
        let fid = fetch.fid;
        match (fetch.phase, reply) {
            (Phase::Walk, Reply::Error(errno)) if *errno == Errno::ENOENT => {
                self.status_fetch = None;
                self.status = Some(ShellStatus::Unsupported);
            }
            (Phase::Walk, Reply::Walk(qids)) if qids.len() == 1 => {
                fetch.tag = self.pipeline.lopen(fid, O_RDONLY)?;
                fetch.phase = Phase::Open;
            }
            (Phase::Open, Reply::Lopen { .. }) => {
                // One byte more than the ceiling, so an oversized line shows.
                fetch.tag = self.pipeline.read(fid, 0, STATUS_BYTES as u32 + 1)?;
                fetch.phase = Phase::Read;
            }
            (Phase::Read, Reply::Read(data)) if data.is_empty() => {
                let fetch = self
                    .status_fetch
                    .take()
                    .expect("a status read is in flight");
                self.forget(fid)?;
                self.status = Some(
                    parse_status(&fetch.buf, self.epoch, self.capabilities)
                        .ok_or(ShellClientError::Protocol("invalid shell status"))?,
                );
            }
            (Phase::Read, Reply::Read(data)) => {
                if data.len() > STATUS_BYTES - fetch.buf.len() {
                    return Err(ShellClientError::Protocol("shell status over its ceiling"));
                }
                fetch.buf.extend_from_slice(data);
                let (offset, left) = (fetch.buf.len() as u64, STATUS_BYTES - fetch.buf.len());
                fetch.tag = self.pipeline.read(fid, offset, left as u32 + 1)?;
            }
            _ => return Err(ShellClientError::Protocol("shell status refused")),
        }
        Ok(true)
    }
}
