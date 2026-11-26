//! fd.rs: `fd:`, a descriptor this process did not open.
//!
//! # Role in the pipeline
//!
//! Everything else in this module opens something. This one adopts what was
//! already open: a socket a supervisor accepted, a pipe a parent set up, a
//! device a launcher opened with privileges tocat does not have. The kernel
//! object is somebody else's; only the reading and writing are ours.
//!
//! # The shape is asked for rather than assumed
//!
//! A descriptor number carries no shape, so it is worked out from two
//! questions the kernel can answer and one the caller has to.
//!
//! `fstat` gives the type, which decides how the descriptor reaches the
//! reactor: a socket, a pipe and a character device are polled, and a regular
//! or block device file is not pollable at all and goes to the blocking pool
//! the way [`file`](super::file) does.
//!
//! `F_GETFL` gives the access mode, which decides the directions. A descriptor
//! opened `O_RDONLY` is a source and using it as the sink is refused by name
//! rather than failing on the first write. This is the answer to the question
//! `file:` answers with `Direction`: there the role decides the open, here the
//! open has already happened and decides the role.
//!
//! `messages` is the part neither answers. It is checked against `SO_TYPE`
//! rather than trusted, so declaring it on a stream socket and omitting it on
//! a datagram socket are both errors naming the fix. Omitting it would be the
//! damaging one: a datagram socket read as a byte stream fuses every boundary
//! it had, silently.
//!
//! # Why the descriptor is duplicated
//!
//! `fcntl(F_DUPFD_CLOEXEC)` gives us one to own, so dropping the connection
//! closes ours and never the caller's. That matters most where it is least
//! expected: `fd:1` is a legitimate thing to write, and closing the process's
//! own standard output on the way out is the sort of thing that is debugged
//! from the symptoms rather than from the cause. The dup is also the validity
//! check, since it answers `EBADF` for a number nobody opened.
//!
//! Duplicating shares the open file description, so the offset and the status
//! flags stay common with the caller. That is why `O_NONBLOCK` is put back by
//! [`descriptor::Nonblocking`] rather than left set.
//!
//! # Things that are easy to lose in a refactor
//!
//! A listening socket is refused. Accepting from an inherited listener is a
//! different endpoint with a `fork` loop behind it, and answering the question
//! with the first connection would make `fd:` mean two things.
//!
//! `accepted` says the peer is already there and tocat is the server, which is
//! what a layer needs to know to answer a handshake rather than start one. It
//! is the only way to get the server side of TLS without a listening scheme
//! underneath it.

use std::os::fd::{BorrowedFd, OwnedFd, RawFd};

use anyhow::Context;
use rustix::{
    fs::FileType,
    io::fcntl_dupfd_cloexec,
    net::{
        SocketType,
        sockopt::{socket_acceptconn, socket_type},
    },
    termios::isatty,
};
use serde::{Deserialize, Serialize};
use tocat_api::normalize;
use tracing::warn;

use crate::endpoint::{
    Connection, Direction, EndpointStream,
    descriptor::{self, Access},
    parse::{Opt, ParseEndpointError},
    sys::size_if_pipe,
};

/// The lowest number a duplicate may take, so a dup of fd 0 does not land back
/// on one of the standard descriptors and confuse a log line.
const LOWEST: RawFd = 3;

#[derive(Debug, Deserialize, Serialize)]
pub struct Fd {
    pub number: RawFd,
    #[serde(default)]
    pub name: Option<String>,

    /// One read is one message. Checked against the socket type at open.
    #[serde(default)]
    pub messages: bool,

    /// The descriptor is a connection somebody else accepted, so a layer over
    /// it answers a handshake rather than starting one.
    #[serde(default)]
    pub accepted: bool,
}

impl Fd {
    const SCHEME: &'static str = "fd";

    pub(super) fn parse<'a>(
        body: &str,
        opts: impl Iterator<Item = Opt<'a>>,
    ) -> Result<Self, ParseEndpointError> {
        if body.is_empty() {
            return Err(ParseEndpointError::Empty);
        }

        let number: RawFd = body
            .parse()
            .map_err(|_| ParseEndpointError::InvalidNumber(body.to_string()))?;

        if number < 0 {
            return Err(ParseEndpointError::InvalidNumber(body.to_string()));
        }

        let mut name = None;
        let mut messages = false;
        let mut accepted = false;

        for opt in opts {
            match normalize(opt.key).as_str() {
                "name" => name = Some(opt.string()?),
                "messages" | "message" | "datagram" | "dgram" => messages = opt.flag()?,
                "accepted" | "accept" | "server" => accepted = opt.flag()?,
                _ => return Err(opt.unsupported(Self::SCHEME)),
            }
        }

        Ok(Self {
            number,
            name,
            messages,
            accepted,
        })
    }

    pub(super) fn label(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("fd://{}", self.number))
    }

    pub(super) fn is_datagram(&self) -> bool {
        self.messages
    }

    /// Whether a layer over this endpoint answers a handshake. See the module
    /// docs for `accepted`.
    pub(super) fn answers_handshake(&self) -> bool {
        self.accepted
    }

    pub(super) async fn connect(
        &self,
        dir: Direction,
        buffer: usize,
    ) -> anyhow::Result<Connection> {
        let number = self.number;

        // SAFETY: the borrow lives only for this call and is never stored. A
        // number nobody opened makes the dup fail with `EBADF`, which is the
        // validity check as well as the copy.
        let fd = fcntl_dupfd_cloexec(unsafe { BorrowedFd::borrow_raw(number) }, LOWEST)
            .with_context(|| format!("adopting descriptor {number}"))?;

        let kind = descriptor::kind(&fd)
            .with_context(|| format!("reading what descriptor {number} is"))?;
        let access = descriptor::access(&fd)
            .with_context(|| format!("reading how descriptor {number} was opened"))?;

        match kind {
            FileType::Socket => self.socket(fd),
            FileType::Fifo => self.pipe(fd, dir, access, buffer),
            FileType::CharacterDevice => self.device(fd, dir, access),
            FileType::RegularFile | FileType::BlockDevice => self.seekable(fd, dir, access),
            other => anyhow::bail!(
                "descriptor {number} is a {}, which is not something to relay",
                describe(other)
            ),
        }
    }

    /// A socket, which is duplex whatever the role and whose type has to agree
    /// with what was declared.
    ///
    /// Compared rather than matched: `SocketType` is a newtype over the raw
    /// constants, so its values are ordinary constants and not patterns.
    fn socket(&self, fd: OwnedFd) -> anyhow::Result<Connection> {
        let number = self.number;

        // Not every family answers this, and one that does not is not a
        // listener either.
        if socket_acceptconn(&fd).unwrap_or(false) {
            anyhow::bail!(
                "descriptor {number} is a listening socket. tocat relays a connection rather than \
                 accepting from one, so pass the accepted connection instead",
            );
        }

        let socket = socket_type(&fd)
            .with_context(|| format!("reading the type of the socket on descriptor {number}"))?;

        if !self.messages {
            if socket == SocketType::STREAM {
                return self.stream(fd, Shape::Duplex);
            }

            // Fusing boundaries is silent and cannot be undone downstream, so
            // it is refused rather than done.
            anyhow::bail!(
                "descriptor {number} is a message socket, and reading it as a byte stream would \
                 fuse every boundary it has: add messages",
            );
        }

        let ends = if socket == SocketType::DGRAM {
            // A zero-length datagram is an ordinary message here, so a read of
            // nothing is not the end of anything.
            false
        } else if socket == SocketType::SEQPACKET {
            true
        } else {
            anyhow::bail!(
                "descriptor {number} is a stream socket, which has no message boundaries to \
                 keep: drop messages",
            );
        };

        self.message_socket(fd, ends)
    }

    /// A pipe, which is one way and says which way in its access mode.
    fn pipe(
        &self,
        fd: OwnedFd,
        dir: Direction,
        access: Access,
        buffer: usize,
    ) -> anyhow::Result<Connection> {
        self.no_messages("a pipe")?;
        self.check_role(dir, access)?;

        // As `stdio:`, and for the same reason: a pipe left at the kernel
        // default stalls its writer at 64 KiB however large the copy buffer is.
        size_if_pipe(&fd, &format!("fd {}", self.number), buffer);

        self.half(fd, dir)
    }

    /// A character device, which may be duplex, one way, or message shaped.
    fn device(&self, fd: OwnedFd, dir: Direction, access: Access) -> anyhow::Result<Connection> {
        // Not refused, unlike `chardev:`: the terminal is already open and the
        // settings are already whatever they are. Worth saying, because a
        // terminal in cooked mode eats control characters and truncates long
        // lines, and this scheme has no way to put back anything it changed.
        if isatty(&fd) {
            warn!(
                fd = self.number,
                "descriptor is a terminal: its settings are used as found and not restored. tty: \
                 is the scheme that manages them",
            );
        }

        if self.messages {
            // A device read of zero bytes is end of file, unlike the datagram
            // socket above where it is an empty message.
            return self.message_socket(fd, true);
        }

        self.check_role(dir, access)?;

        if access == Access::ReadWrite {
            return self.stream(fd, Shape::Duplex);
        }

        self.half(fd, dir)
    }

    /// A regular file or a block device: not pollable, so not the reactor.
    ///
    /// Half-duplex by role for the same reason `file:` is. The two directions
    /// would share one offset, and reads and writes taking turns to move it is
    /// never what anybody meant.
    fn seekable(&self, fd: OwnedFd, dir: Direction, access: Access) -> anyhow::Result<Connection> {
        self.no_messages("a file")?;
        self.check_role(dir, access)?;

        // Whatever offset the descriptor arrived with is kept: it is shared
        // with the caller, who is the one who knows what it means.
        let file = tokio::fs::File::from_std(std::fs::File::from(fd));

        Ok(match dir {
            Direction::Source => EndpointStream::read_only(file),
            Direction::Sink => EndpointStream::write_only(file),
        }
        .into_connection())
    }

    fn no_messages(&self, what: &str) -> anyhow::Result<()> {
        if self.messages {
            anyhow::bail!(
                "descriptor {} is {what}, which has no message boundaries: drop messages",
                self.number,
            );
        }

        Ok(())
    }

    /// Refuse the role the descriptor was not opened for.
    fn check_role(&self, dir: Direction, access: Access) -> anyhow::Result<()> {
        let number = self.number;

        match dir {
            Direction::Source if !access.reads() => {
                anyhow::bail!("descriptor {number} is open write-only, so it cannot be the source")
            }
            Direction::Sink if !access.writes() => {
                anyhow::bail!("descriptor {number} is open read-only, so it cannot be the sink")
            }
            _ => Ok(()),
        }
    }

    /// One direction of a pollable descriptor, chosen by role.
    fn half(&self, fd: OwnedFd, dir: Direction) -> anyhow::Result<Connection> {
        self.stream(
            fd,
            match dir {
                Direction::Source => Shape::Read,
                Direction::Sink => Shape::Write,
            },
        )
    }

    /// Register a pollable descriptor and keep the flag guard with it.
    fn stream(&self, fd: OwnedFd, shape: Shape) -> anyhow::Result<Connection> {
        let guard = self.nonblocking(&fd)?;
        let stream = descriptor::Stream::new(fd).with_context(|| self.poll_advice())?;

        let stream = match shape {
            Shape::Duplex => EndpointStream::Duplex(Box::new(stream)),
            Shape::Read => EndpointStream::read_only(stream),
            Shape::Write => EndpointStream::write_only(stream),
        };

        Ok(keep(stream.into_connection(), guard))
    }

    /// The same, for the message shape.
    fn message_socket(&self, fd: OwnedFd, ends: bool) -> anyhow::Result<Connection> {
        let guard = self.nonblocking(&fd)?;
        let socket = descriptor::Messages::new(fd, ends).with_context(|| self.poll_advice())?;

        Ok(keep(
            EndpointStream::message(socket).into_connection(),
            guard,
        ))
    }

    fn nonblocking(&self, fd: &OwnedFd) -> anyhow::Result<Option<descriptor::Nonblocking>> {
        descriptor::Nonblocking::set(fd)
            .with_context(|| format!("making descriptor {} non-blocking", self.number))
    }

    fn poll_advice(&self) -> String {
        format!(
            "registering descriptor {} with the reactor. A descriptor the kernel will not poll \
             cannot be relayed this way",
            self.number,
        )
    }
}

/// Which byte shape a pollable descriptor ends up as.
enum Shape {
    Duplex,
    Read,
    Write,
}

/// Attach the flag guard, where there was one to take.
fn keep(connection: Connection, guard: Option<descriptor::Nonblocking>) -> Connection {
    match guard {
        Some(guard) => connection.with_keepalive(guard),
        None => connection,
    }
}

/// What to call a type in a refusal.
fn describe(kind: FileType) -> &'static str {
    match kind {
        FileType::Directory => "directory",
        FileType::Symlink => "symlink",
        _ => "descriptor of an unknown kind",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::{EndpointSpec, LayerSpec, Tls, Transport};

    fn fd(s: &str) -> Fd {
        match s.parse::<EndpointSpec>().expect("parses").transport {
            Transport::Fd(e) => e,
            other => panic!("wrong variant: {other:?}"),
        }
    }

    fn err(s: &str) -> ParseEndpointError {
        s.parse::<EndpointSpec>().expect_err("rejected")
    }

    #[test]
    fn the_body_is_the_descriptor_number() {
        assert_eq!(fd("fd:3").number, 3);
        assert_eq!(fd("fd:0").number, 0);
    }

    #[test]
    fn a_number_is_required_and_has_to_be_one() {
        assert!(matches!(err("fd:"), ParseEndpointError::Empty));
        assert!(matches!(
            err("fd:stdin"),
            ParseEndpointError::InvalidNumber(_)
        ));
        assert!(matches!(err("fd:-1"), ParseEndpointError::InvalidNumber(_)));
    }

    #[test]
    fn the_shape_defaults_to_a_byte_stream() {
        let e = fd("fd:3");

        assert!(!e.messages);
        assert!(!e.is_datagram());
        assert!(!e.answers_handshake());
    }

    #[test]
    fn the_shape_can_be_declared() {
        assert!(fd("fd:3,messages").is_datagram());
        assert!(fd("fd:3,dgram").is_datagram());
    }

    /// The socket-activation case: the peer is already there and tocat is the
    /// server, on a descriptor it never listened on.
    #[test]
    fn an_accepted_descriptor_answers_the_handshake() {
        let spec: EndpointSpec = "fd:3,accepted".parse().expect("parses");

        assert!(spec.transport.answers_handshake());
        assert!(!spec.transport.is_listen(), "there is no accept loop here");
    }

    /// The server side of TLS wants a certificate, and asking for it is what
    /// the handshake side is for: the same layer over a plain `fd:` is a
    /// client and takes none.
    #[test]
    fn the_handshake_side_reaches_the_layer_check() {
        fn with_tls(spec: &str) -> EndpointSpec {
            EndpointSpec {
                transport: Transport::Fd(fd(spec)),
                layers: vec![LayerSpec::Tls(Tls::default())],
            }
        }

        assert!(with_tls("fd:3").check().is_ok());
        assert!(with_tls("fd:3,accepted").check().is_err());
        assert!(with_tls("fd:3,messages").check().is_err());
    }

    #[test]
    fn an_option_the_scheme_does_not_take_is_an_error() {
        assert!(matches!(
            err("fd:3,fork"),
            ParseEndpointError::UnsupportedOption { .. }
        ));
        assert!(matches!(
            err("fd:3,access=read"),
            ParseEndpointError::UnsupportedOption { .. }
        ));
    }

    #[test]
    fn a_label_falls_back_to_the_number() {
        assert_eq!(fd("fd:3").label(), "fd://3");
        assert_eq!(fd("fd:3,name=upstream").label(), "upstream");
    }
}
