//! The end of each pass: sleep until Session has news or a pause ends.
use sophia_shell_client::{ShellClientError, ShellConnection};
use std::time::Duration;

/// This panel does not draw workspace indicators. Their object can arrive after
/// its event was handled, and an unread one ends every wait at once.
pub fn rest(connection: &mut ShellConnection, sleep: Duration) -> Result<(), ShellClientError> {
    while connection.take_indicators()?.is_some() {}
    connection.wait_for_io(sleep)
}
