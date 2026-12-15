use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

const READ_SIZE: usize = 4096;
const MAX_READS_PER_BATCH: usize = 128;
const BATCH_BYTES: usize = 64 * 1024;

pub(super) struct Output {
    chunks: Receiver<Vec<u8>>,
    stop_reader: UnixStream,
}

impl Output {
    pub(super) fn start(mut pty: File) -> io::Result<Self> {
        let (stop_reader, cancel) = UnixStream::pair()?;
        let (tx, chunks) = sync_channel(MAX_READS_PER_BATCH);
        std::thread::Builder::new()
            .name("rowser-pty".into())
            .spawn(move || {
                let mut fds = [pty.as_raw_fd(), cancel.as_raw_fd()].map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                let mut buf = [0; READ_SIZE];
                loop {
                    // SAFETY: both descriptors remain owned by this thread while poll runs.
                    if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    // On shell exit, deliver bytes already in the PTY before closing the channel.
                    if fds[0].revents == 0 {
                        break;
                    }
                    match pty.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            chunks,
            stop_reader,
        })
    }

    pub(super) fn finish(&self) {
        let _ = self.stop_reader.shutdown(std::net::Shutdown::Write);
    }

    pub(super) fn drain(&self, batch: &mut Vec<u8>) -> io::Result<()> {
        batch.clear();
        for _ in 0..MAX_READS_PER_BATCH {
            if batch.len() + READ_SIZE > BATCH_BYTES {
                break;
            }
            match self.chunks.try_recv() {
                Ok(chunk) => batch.extend_from_slice(&chunk),
                Err(TryRecvError::Disconnected) if batch.is_empty() => {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                Err(_) => break,
            }
        }
        Ok(())
    }
}
