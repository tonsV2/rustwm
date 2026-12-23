//! Hands the latest screenshot to clients that paste it.

use std::{
    fs::File,
    io::{self, Write},
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    thread,
    time::Duration,
};

use smithay::reexports::rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
};
use tracing::{debug, warn};

pub const PNG_MIME: &str = "image/png";

/// How long a client may go without reading before it is given up on.
const STALLED: Duration = Duration::from_secs(10);

/// Writes `png` to `fd` on a thread of its own, since the pipe holds only a
/// part of it until the client reads.
pub fn send_png(png: Arc<[u8]>, fd: OwnedFd) {
    let spawned = thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || {
            if let Err(err) = write_all(File::from(fd), &png, STALLED) {
                // Clients may close the pipe early, having seen enough.
                debug!(%err, "a client did not read the whole screenshot");
            }
        });
    if let Err(err) = spawned {
        warn!(%err, "failed to start a thread to paste a screenshot");
    }
}

/// Writes all of `data`, giving up when the reader takes nothing for
/// `stalled`, so a client that never reads does not keep the thread forever.
fn write_all(mut pipe: File, mut data: &[u8], stalled: Duration) -> io::Result<()> {
    // A blocking write would wait for the reader without a time limit.
    let flags = fcntl_getfl(&pipe)?;
    fcntl_setfl(&pipe, flags | OFlags::NONBLOCK)?;
    while !data.is_empty() {
        match pipe.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => data = &data[written..],
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => wait_writable(&pipe, stalled)?,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn wait_writable(pipe: &impl AsFd, timeout: Duration) -> io::Result<()> {
    let timeout = Timespec {
        tv_sec: timeout.as_secs() as i64,
        tv_nsec: timeout.subsec_nanos().into(),
    };
    let mut fds = [PollFd::new(pipe, PollFlags::OUT)];
    match poll(&mut fds, Some(&timeout)) {
        Ok(0) => Err(io::ErrorKind::TimedOut.into()),
        Ok(_) => Ok(()),
        // The write is tried again, and waits again if it must.
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    /// More than a pipe holds.
    const LARGE: usize = 1 << 20;

    #[test]
    fn a_slow_reader_gets_everything() {
        let (mut reader, writer) = io::pipe().unwrap();
        let png: Arc<[u8]> = (0..LARGE).map(|i| i as u8).collect();
        send_png(png.clone(), writer.into());
        thread::sleep(Duration::from_millis(50));
        let mut read = Vec::new();
        reader.read_to_end(&mut read).unwrap();
        assert!(read == *png);
    }

    #[test]
    fn a_reader_that_never_reads_is_given_up_on() {
        let (_reader, writer) = io::pipe().unwrap();
        let pipe = File::from(OwnedFd::from(writer));
        let result = write_all(pipe, &vec![0; LARGE], Duration::from_millis(20));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_reader_that_is_gone_is_an_error() {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let pipe = File::from(OwnedFd::from(writer));
        let result = write_all(pipe, b"png", Duration::from_secs(1));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
}
