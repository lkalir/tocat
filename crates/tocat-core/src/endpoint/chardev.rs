//! chardev.rs: `chardev:`, a character device that is not a terminal.
//!
//! # Role in the pipeline
//!
//! Opens a device node and hands the relay one descriptor to read and write.
//! The shape it produces is whichever of the two the caller declared:
//! [`descriptor::Stream`] for bytes, [`descriptor::Messages`] for a device
//! where one read is one message, which reaches the rest of tocat as
//! [`DatagramSocket::Boxed`] exactly as `tun:` does.
//!
//! # Why the caller declares the shape
//!
//! Nothing about a device node says whether a read returns a slice of a stream
//! or one whole message. `/dev/rpmsg0` and `/dev/hidraw0` deliver messages;
//! plenty of other nodes deliver bytes; `fstat` reports `S_IFCHR` for all of
//! them. Guessing would mean fusing message boundaries on some devices and
//! inventing them on others, both silently, so `messages` is an option and the
//! default is the conservative one.
//!
//! # Where the line falls against the neighbouring schemes
//!
//! [`file`](super::file) with `device` is the half-duplex form and stays the
//! right answer for the devices you stream through in one direction:
//! `/dev/urandom`, `/dev/null`, a tape. It is also the only one of the three
//! that works on a device the kernel will not poll, since it reads from the
//! blocking pool rather than the reactor.
//!
//! [`tty`](super::tty) is a terminal, which is a character device with line
//! settings that belong to the system and have to be put back. A terminal is
//! refused here rather than opened, because this scheme has nowhere to keep
//! them and leaving a device raw changes what the next program to open it
//! sees.
//!
//! So: one way, or not pollable, is `file:`; a terminal is `tty:`; everything
//! else duplex or message shaped is here.
//!
//! # Things that are easy to lose in a refactor
//!
//! The path is checked before it is opened. Opening a device node can have
//! side effects, so a path that is not a character device has to be refused
//! from its metadata rather than from the descriptor.
//!
//! `O_NOCTTY` is passed even though a terminal is refused a moment later: the
//! refusal happens after the open, and without the flag a relay that is a
//! session leader would have acquired the terminal by then.
//!
//! [`DatagramSocket::Boxed`]: crate::endpoint::DatagramSocket::Boxed

use std::{os::unix::fs::FileTypeExt, path::PathBuf};

use anyhow::Context;
use rustix::{
    fs::{Mode, OFlags, open},
    termios::isatty,
};
use serde::{Deserialize, Serialize};
use tocat_api::normalize;

use crate::endpoint::{
    Connection, Direction, EndpointStream,
    descriptor::{self, Access},
    parse::{Opt, ParseEndpointError},
};

#[derive(Debug, Deserialize, Serialize)]
pub struct Chardev {
    pub path: PathBuf,
    #[serde(default)]
    pub name: Option<String>,

    /// Which directions to open the device for, and therefore which roles it
    /// can take. A device opened `read` is a source and nothing else.
    #[serde(default)]
    pub access: Access,

    /// One read is one message. See the module docs for why this is declared
    /// rather than detected.
    #[serde(default)]
    pub messages: bool,
}

impl Chardev {
    const SCHEME: &'static str = "chardev";

    pub(super) fn parse<'a>(
        body: &str,
        opts: impl Iterator<Item = Opt<'a>>,
    ) -> Result<Self, ParseEndpointError> {
        if body.is_empty() {
            return Err(ParseEndpointError::Empty);
        }

        let mut name = None;
        let mut access = Access::default();
        let mut messages = false;

        for opt in opts {
            match normalize(opt.key).as_str() {
                "name" => name = Some(opt.string()?),
                "access" => access = opt.text()?.parse()?,
                "messages" | "message" | "datagram" | "dgram" => messages = opt.flag()?,
                _ => return Err(opt.unsupported(Self::SCHEME)),
            }
        }

        let spec = Self {
            path: PathBuf::from(body),
            name,
            access,
            messages,
        };

        spec.validate()?;

        Ok(spec)
    }

    /// A message endpoint has both halves or neither.
    ///
    /// `EndpointStream::Datagram` carries one socket that both directions
    /// share, and there is no spelling of it with a direction missing. Rather
    /// than accept the pair and fail on the first write with `EBADF`, the
    /// combination is refused where it is written.
    fn validate(&self) -> Result<(), ParseEndpointError> {
        if self.messages && self.access != Access::ReadWrite {
            return Err(ParseEndpointError::Conflict {
                scheme: Self::SCHEME,
                reason: "a message endpoint has no one-way form, so messages cannot be combined \
                         with access=read or access=write",
            });
        }

        Ok(())
    }

    pub(super) fn label(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("chardev://{}", self.path.display()))
    }

    /// True where this endpoint carries messages rather than bytes.
    pub(super) fn is_datagram(&self) -> bool {
        self.messages
    }

    /// Refuse the role the access mode cannot serve, before anything is open.
    fn check_role(&self, dir: Direction) -> anyhow::Result<()> {
        let path = self.path.display();

        match dir {
            Direction::Source if !self.access.reads() => {
                anyhow::bail!("{path} is opened write-only, so it cannot be the source")
            }
            Direction::Sink if !self.access.writes() => {
                anyhow::bail!("{path} is opened read-only, so it cannot be the sink")
            }
            _ => Ok(()),
        }
    }

    /// Refuse a path that is not a character device, from its metadata.
    ///
    /// The error names what was found, so a wrong path, a block device and a
    /// regular file read differently, and each of the three has a different
    /// answer.
    fn check_path(&self) -> anyhow::Result<()> {
        let path = self.path.display();
        let meta = std::fs::metadata(&self.path).with_context(|| format!("opening {path}"))?;
        let kind = meta.file_type();

        if kind.is_char_device() {
            return Ok(());
        }

        if kind.is_block_device() {
            anyhow::bail!(
                "{path} is a block device, which is seekable and one way: use \
                 file:{path},device"
            );
        }

        anyhow::bail!("{path} is not a character device");
    }

    pub(super) async fn connect(&self, dir: Direction) -> anyhow::Result<Connection> {
        let path = self.path.display();

        self.check_role(dir)?;
        self.check_path()?;

        // `NOCTTY` so a terminal cannot be acquired between the open and the
        // refusal below; `NONBLOCK` because the reactor needs it, and because
        // an open that waits on the device would look like a hang.
        let fd = open(
            &self.path,
            self.access.flags() | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("opening {path}"))?;

        if isatty(&fd) {
            anyhow::bail!(
                "{path} is a terminal: use tty:{path}, which applies the line settings and puts \
                 back the ones it found"
            );
        }

        if self.messages {
            // A device read of zero bytes is end of file, unlike a datagram
            // socket where it is an empty message.
            let socket =
                descriptor::Messages::new(fd, true).with_context(|| poll_advice(&self.path))?;

            return Ok(EndpointStream::message(socket).into_connection());
        }

        let stream = descriptor::Stream::new(fd).with_context(|| poll_advice(&self.path))?;

        Ok(match self.access {
            Access::ReadWrite => EndpointStream::Duplex(Box::new(stream)),
            Access::Read => EndpointStream::read_only(stream),
            Access::Write => EndpointStream::write_only(stream),
        }
        .into_connection())
    }
}

/// The context for a failed registration, which is nearly always the same
/// thing: a device driver with no `poll`, which the reactor reports as `EPERM`
/// and which has a different scheme rather than a workaround.
fn poll_advice(path: &std::path::Path) -> String {
    let path = path.display();

    format!(
        "registering {path} with the reactor. A device the kernel will not poll can still be read \
         one way through file:{path},device"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::{EndpointSpec, LayerSpec, Tls, Transport};

    fn chardev(s: &str) -> Chardev {
        match s.parse::<EndpointSpec>().expect("parses").transport {
            Transport::Chardev(e) => e,
            other => panic!("wrong variant: {other:?}"),
        }
    }

    fn err(s: &str) -> ParseEndpointError {
        s.parse::<EndpointSpec>().expect_err("rejected")
    }

    #[test]
    fn the_body_is_the_device_path() {
        assert_eq!(
            chardev("chardev:/dev/rpmsg0").path,
            PathBuf::from("/dev/rpmsg0")
        );
    }

    #[test]
    fn a_path_is_required() {
        assert!(matches!(err("chardev:"), ParseEndpointError::Empty));
    }

    /// Duplex bytes, which is the shape the neighbouring schemes cannot make.
    #[test]
    fn the_default_is_duplex_bytes() {
        let e = chardev("chardev:/dev/rpmsg0");

        assert_eq!(e.access, Access::ReadWrite);
        assert!(!e.messages);
        assert!(!e.is_datagram());
    }

    #[test]
    fn the_shape_can_be_declared() {
        assert!(chardev("chardev:/dev/rpmsg0,messages").is_datagram());
        assert!(chardev("chardev:/dev/hidraw0,dgram").is_datagram());
    }

    #[test]
    fn access_takes_the_spellings_people_reach_for() {
        assert_eq!(chardev("chardev:/dev/x,access=r").access, Access::Read);
        assert_eq!(chardev("chardev:/dev/x,access=read").access, Access::Read);
        assert_eq!(chardev("chardev:/dev/x,access=wo").access, Access::Write);
        assert_eq!(
            chardev("chardev:/dev/x,access=rw").access,
            Access::ReadWrite
        );
        assert!(matches!(
            err("chardev:/dev/x,access=sideways"),
            ParseEndpointError::InvalidFlag(_)
        ));
    }

    /// The pair has no coherent reading: a message endpoint hands both halves
    /// to the relay or neither.
    #[test]
    fn a_one_way_message_device_is_refused() {
        assert!(matches!(
            err("chardev:/dev/rpmsg0,messages,access=read"),
            ParseEndpointError::Conflict { .. }
        ));
        assert!(matches!(
            err("chardev:/dev/rpmsg0,messages,access=write"),
            ParseEndpointError::Conflict { .. }
        ));
    }

    #[test]
    fn an_option_the_scheme_does_not_take_is_an_error() {
        assert!(matches!(
            err("chardev:/dev/rpmsg0,fork"),
            ParseEndpointError::UnsupportedOption { .. }
        ));
        assert!(matches!(
            err("chardev:/dev/rpmsg0,b115200"),
            ParseEndpointError::UnsupportedOption { .. }
        ));
    }

    /// TLS fuses boundaries, so it cannot sit over the message shape. The byte
    /// shape is a plain stream and takes it, which is the whole reason the two
    /// are one scheme with an option rather than two schemes.
    #[test]
    fn a_fusing_layer_is_refused_over_messages_and_allowed_over_bytes() {
        fn with_tls(spec: &str) -> EndpointSpec {
            EndpointSpec {
                transport: Transport::Chardev(chardev(spec)),
                layers: vec![LayerSpec::Tls(Tls::default())],
            }
        }

        assert!(with_tls("chardev:/dev/rpmsg0").check().is_ok());
        assert!(with_tls("chardev:/dev/rpmsg0,messages").check().is_err());
    }

    #[test]
    fn a_label_falls_back_to_the_path() {
        assert_eq!(
            chardev("chardev:/dev/rpmsg0").label(),
            "chardev:///dev/rpmsg0"
        );
        assert_eq!(chardev("chardev:/dev/rpmsg0,name=radio").label(), "radio");
    }
}
