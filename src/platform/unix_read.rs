use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub(crate) fn timed<T>(
    stream: &mut UnixStream,
    timeout: Duration,
    read: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    let configured = stream.set_read_timeout(Some(timeout));
    after_timeout(stream, configured, timeout, read)
}

fn after_timeout<T>(
    stream: &mut UnixStream,
    configured: io::Result<()>,
    timeout: Duration,
    read: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    if configured.is_ok() {
        return read(stream);
    }
    // Darwin can reject SO_RCVTIMEO after peer close even with unread
    // bytes. Never fall back to a blocking read on an unconfigured fd.
    read(&mut DeadlineReader {
        stream,
        deadline: std::time::Instant::now() + timeout,
    })
}

struct DeadlineReader<'a> {
    stream: &'a UnixStream,
    deadline: std::time::Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::fd::AsRawFd;
        loop {
            if std::time::Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // SAFETY: the borrowed socket stays live and buf is writable for its length.
            let n = unsafe {
                libc::recv(
                    self.stream.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(1)),
                io::ErrorKind::Interrupted => continue,
                _ => return Err(err),
            }
        }
    }
}

#[test]
fn timeout_failure_still_reads_buffered_release_without_blocking() {
    use std::io::Write;
    let fail = || Err(io::Error::from_raw_os_error(libc::EINVAL));
    let read = |r: &mut dyn Read| {
        let mut byte = [0];
        r.read_exact(&mut byte)?;
        Ok(byte[0])
    };
    for byte in b"PFR" {
        let (mut rx, mut tx) = UnixStream::pair().unwrap();
        tx.write_all(&[*byte]).unwrap();
        drop(tx);
        assert_eq!(
            after_timeout(&mut rx, fail(), Duration::from_secs(1), read).unwrap(),
            *byte
        );
        assert_eq!(
            after_timeout(&mut rx, fail(), Duration::from_secs(1), read)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
    let (mut rx, _tx) = UnixStream::pair().unwrap();
    assert_eq!(
        after_timeout(&mut rx, fail(), Duration::from_millis(5), read)
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
}
