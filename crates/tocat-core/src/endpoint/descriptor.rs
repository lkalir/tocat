//! descriptor.rs: an open file descriptor, as one of the two shapes the relay
//! understands.
//!
//! # Role in the pipeline
//!
//! This sits between a raw descriptor and [`EndpointStream`]. It is where the
//! schemes that have no tokio type of their own reach the reactor: `tty:`
//! borrows a terminal, `chardev:` opens a character device, and `fd:` adopts
//! whatever somebody else opened. None of the three is a socket tokio already
//! wraps, and all three end up doing the same `read` and `write` on a
//! registered descriptor, so that part lives here once.
//!
//! [`Stream`] is the byte shape and [`Messages`] is the message shape. Which
//! one applies is not decidable here and never will be: a descriptor does not
//! say whether a read returns a slice of a stream or one whole message. The
//! scheme decides, which is why `chardev:` and `fd:` make the caller declare
//! it, and why `fd:` then checks the claim against the socket type.
//!
//! # Non-blocking is a precondition, not a detail
//!
//! [`AsyncFd`] reports readiness; it does not make a blocking descriptor
//! yield. A descriptor registered without `O_NONBLOCK` will block a runtime
//! thread inside `read` the first time readiness is stale, which shows up as a
//! relay that intermittently stops rather than as an error.
//!
//! A scheme that opens the descriptor itself passes `O_NONBLOCK` at open. A
//! scheme that adopts one uses [`Nonblocking`], which puts the flag back on the
//! way out: the flag belongs to the open file description rather than to the
//! descriptor, so setting it is visible to every dup of it, including the ones
//! held by the process that passed it over.
//!
//! # Things that are easy to lose in a refactor
//!
//! `AsyncFd::new` answers `EPERM` for a descriptor the kernel will not poll, a
//! regular file being the usual one. That is a shape question rather than a
//! failure to paper over, so the error is returned and the scheme turns it
//! into advice.
//!
//! [`EndpointStream`]: crate::endpoint::EndpointStream

use std::{
    io,
    os::fd::{AsFd, OwnedFd},
    pin::Pin,
    str::FromStr,
    task::{Context, Poll},
};

use futures::future::BoxFuture;
use rustix::fs::{FileType, OFlags, fcntl_getfl, fcntl_setfl, fstat};
use serde::{Deserialize, Serialize};
use tocat_api::normalize;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, unix::AsyncFd};
use tracing::{debug, warn};

use crate::endpoint::{parse::ParseEndpointError, stream::MessageSocket};

/// Which directions a descriptor supports.
///
/// Declared by `chardev:`, where it decides the open flags, and discovered by
/// `fd:`, where the descriptor arrived already open. One type for both because
/// the question is the same either way, and because the half-duplex rules
/// downstream do not care which of the two answered it.
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Access {
    #[default]
    ReadWrite,
    Read,
    Write,
}

impl Access {
    pub(super) fn reads(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }

    pub(super) fn writes(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }

    /// The open flags this asks for.
    pub(super) fn flags(self) -> OFlags {
        match self {
            Self::ReadWrite => OFlags::RDWR,
            Self::Read => OFlags::RDONLY,
            Self::Write => OFlags::WRONLY,
        }
    }
}

impl FromStr for Access {
    type Err = ParseEndpointError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match normalize(s).as_str() {
            "rw" | "readwrite" | "duplex" | "both" => Ok(Self::ReadWrite),
            "r" | "ro" | "read" | "readonly" => Ok(Self::Read),
            "w" | "wo" | "write" | "writeonly" => Ok(Self::Write),
            _ => Err(ParseEndpointError::InvalidFlag(s.to_string())),
        }
    }
}

/// What the descriptor turned out to be.
pub(super) fn kind(fd: impl AsFd) -> io::Result<FileType> {
    Ok(FileType::from_raw_mode(fstat(fd)?.st_mode))
}

/// The access mode a descriptor was opened with.
///
/// `O_RDONLY` is zero, so this compares the mode bits rather than asking
/// `contains`, which would answer true for every descriptor.
pub(super) fn access(fd: impl AsFd) -> io::Result<Access> {
    let mode = fcntl_getfl(fd)?.intersection(OFlags::RWMODE);

    Ok(if mode == OFlags::RDWR {
        Access::ReadWrite
    } else if mode == OFlags::WRONLY {
        Access::Write
    } else {
        Access::Read
    })
}

/// `O_NONBLOCK` on a descriptor this process did not open, put back on drop.
///
/// The flag is shared with whoever else holds the open file description: the
/// supervisor that passed us fd 3, or the shell on the other end of an
/// inherited fd 1. Leaving it set is how their next `read` returns `EAGAIN`
/// for no reason they can see.
///
/// Rides on [`Connection::keepalive`], so it outlives the transfer rather than
/// the setup, in the same way `tty:` keeps the terminal settings it found.
///
/// [`Connection::keepalive`]: crate::endpoint::Connection::keepalive
pub(super) struct Nonblocking {
    fd: OwnedFd,
    original: OFlags,
}

impl Nonblocking {
    /// `None` where the descriptor already had the flag, which is nothing to
    /// undo rather than nothing to do.
    pub(super) fn set(fd: &OwnedFd) -> io::Result<Option<Self>> {
        let original = fcntl_getfl(fd)?;

        if original.contains(OFlags::NONBLOCK) {
            return Ok(None);
        }

        fcntl_setfl(fd, original | OFlags::NONBLOCK)?;

        Ok(Some(Self {
            fd: fd.try_clone()?,
            original,
        }))
    }
}

impl Drop for Nonblocking {
    fn drop(&mut self) {
        // Best effort by necessity: this runs during teardown, where there is
        // nobody left to report to.
        match fcntl_setfl(&self.fd, self.original) {
            Ok(()) => debug!("descriptor flags restored"),
            Err(error) => warn!(%error, "could not restore the descriptor flags"),
        }
    }
}

/// `AsyncRead`/`AsyncWrite` over a descriptor.
///
/// The two directions share one descriptor, which is what makes this the wrong
/// shape for a seekable path: there would be one file offset for both to
/// fight over. Every scheme that reaches here has none.
pub(super) struct Stream(AsyncFd<OwnedFd>);

impl Stream {
    pub(super) fn new(fd: OwnedFd) -> io::Result<Self> {
        // SAFETY: fd is an open, valid fd that the Stream now owns
        Ok(Self(unsafe { AsyncFd::register(fd)? }))
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let mut ready = std::task::ready!(self.0.poll_read_ready(cx))?;

            let read = ready.try_io(|inner| {
                rustix::io::read(inner.get_ref().as_fd(), buf.initialize_unfilled())
                    .map_err(io::Error::from)
            });

            match read {
                Ok(Ok(n)) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Ok(Err(e)) => return Poll::Ready(Err(e)),
                // Readiness was stale, so ask again.
                Err(_would_block) => continue,
            }
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            let mut ready = std::task::ready!(self.0.poll_write_ready(cx))?;

            let written = ready.try_io(|inner| {
                rustix::io::write(inner.get_ref().as_fd(), buf).map_err(io::Error::from)
            });

            match written {
                Ok(result) => return Poll::Ready(result),
                Err(_would_block) => continue,
            }
        }
    }

    /// Nothing is buffered on this side: a write is a `write`.
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    /// A descriptor has no half-close. Closing it is the only shutdown there
    /// is, and that happens when the connection drops.
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// The same descriptor as a message endpoint: one `read` is one message.
///
/// `read` and `write` rather than `recv` and `send`, because this serves a
/// datagram socket and a message-oriented character device alike and the
/// syscalls behave the same on both. A message longer than the buffer is
/// truncated, which is the rule everywhere else in
/// [`DatagramSocket`](crate::endpoint::DatagramSocket) too.
pub(super) struct Messages {
    fd: AsyncFd<OwnedFd>,
    /// Whether a zero-length read means end of stream.
    ///
    /// It does on a character device and on `SOCK_SEQPACKET`, where it is the
    /// peer's shutdown. It does not on `SOCK_DGRAM`, where a zero-length
    /// datagram is an ordinary message and ending the direction on one would
    /// be a silent early exit. `read` cannot tell the two apart, so the
    /// opening code decides from the socket type and says so here.
    ends: bool,
}

impl Messages {
    pub(super) fn new(fd: OwnedFd, ends: bool) -> io::Result<Self> {
        Ok(Self {
            // SAFETY: fd is an open, valid fd that Messages now owns
            fd: unsafe { AsyncFd::register(fd)? },
            ends,
        })
    }
}

impl MessageSocket for Messages {
    fn recv<'a>(&'a self, buf: &'a mut [u8]) -> BoxFuture<'a, io::Result<Option<usize>>> {
        Box::pin(async move {
            loop {
                let mut ready = self.fd.readable().await?;

                let read = ready.try_io(|inner| {
                    rustix::io::read(inner.get_ref().as_fd(), &mut *buf).map_err(io::Error::from)
                });

                match read {
                    Ok(Ok(0)) if self.ends => return Ok(None),
                    Ok(Ok(n)) => return Ok(Some(n)),
                    Ok(Err(e)) => return Err(e),
                    Err(_would_block) => continue,
                }
            }
        })
    }

    fn send<'a>(&'a self, buf: &'a [u8]) -> BoxFuture<'a, io::Result<usize>> {
        Box::pin(async move {
            loop {
                let mut ready = self.fd.writable().await?;

                let written = ready.try_io(|inner| {
                    rustix::io::write(inner.get_ref().as_fd(), buf).map_err(io::Error::from)
                });

                match written {
                    Ok(result) => return result,
                    Err(_would_block) => continue,
                }
            }
        })
    }
}
