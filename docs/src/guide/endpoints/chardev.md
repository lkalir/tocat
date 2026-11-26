# `chardev`

Opens a character device that is not a terminal, in both directions on one
descriptor.

```console
$ tocat chardev:/dev/rpmsg0,messages tcp-listen:9000,fork
```

That is a remote processor's message endpoint reachable over the network, with
each message crossing the relay whole.

## Which of the three device schemes you want

A character device can reach tocat three ways, and the one to pick is decided by
the shape you need rather than by the device.

| You want                                     | Use                             |
| -------------------------------------------- | ------------------------------- |
| To read it, or to write it, in one direction | [`file`](file.md) with `device` |
| Both directions, or whole messages           | `chardev`                       |
| A terminal or a serial port                  | [`tty`](tty.md)                 |

[`file:`](file.md) is half-duplex by role, which is right for `/dev/urandom`, a
tape or `/dev/null`, and it is the only one of the three that works on a device
the kernel will not poll, because it reads from a thread rather than from the
reactor. `chardev:` refuses such a device and says so.

[`tty:`](tty.md) is a terminal, which needs line settings applied and the ones
it found put back afterwards. `chardev:` has nowhere to keep them, so a path
that turns out to be a terminal is refused rather than opened, with the `tty:`
spelling in the error.

## Bytes or messages

The default is a byte stream. `messages` says that one read is one message and
one write is one message, which makes this a datagram endpoint in every sense
the rest of tocat uses: boundaries are preserved through the pipeline, a message
longer than [`buffer-size`](../buffers.md) is truncated rather than split, and a
fusing layer such as [`tls`](tls.md) is refused before anything opens.

```console
$ tocat chardev:/dev/hidraw0,messages 'tee,format=hex' file:reports.bin
```

**You have to say which it is, because the kernel will not.** `/dev/rpmsg0`
delivers messages and `/dev/hidraw0` delivers one HID report per read, while
plenty of other nodes deliver bytes, and `stat` reports a character device for
all of them. Detecting it is not possible, so guessing it would silently fuse
boundaries on some devices and invent them on others.

Aliases: `message`, `datagram`, `dgram`.

## Options

| Option         | Default      | Description                                                     |
| -------------- | ------------ | --------------------------------------------------------------- |
| `messages`     | off          | One read is one message. Aliases `message`, `datagram`, `dgram` |
| `access=WHICH` | `read-write` | `read-write`, `read` or `write`. `rw`, `r` and `w` also work    |
| `name=TEXT`    | the path     | The label this endpoint is known by                             |

**`access` decides which roles the endpoint can take**, because it decides the
open flags. A device opened `access=read` is a source and using it as the sink
is an error naming the path, rather than an `EBADF` on the first write. Leave it
alone for a device you talk to both ways.

`access` and `messages` cannot be combined: a message endpoint hands both halves
to the relay or neither, so there is no one-way form of it to ask for.

## When the transfer ends

It does not, on its own, in either shape. A duplex descriptor has no half-close
to send when one direction runs out, and a message endpoint has no end of stream
at all. A `chardev:` relay ends on a signal, when the endpoint at the other end
closes both ways, or when a [`timeout`](../plugins/timeout.md) or
[`limit`](../plugins/limit.md) stage decides it has seen enough.

That is the trade for duplex, and it is why [`file:`](file.md) stays half-duplex
by role: `tocat file:in.bin tcp:host:9000` exits at end of file precisely
because the reverse direction does not exist to wait on.

## Permissions

Nothing here needs privilege beyond the device node's own permissions, which is
usually group membership: `dialout`, `plugdev` or whatever a udev rule assigned.
A device tocat cannot open fails at startup with the path and the operating
system's reason.
