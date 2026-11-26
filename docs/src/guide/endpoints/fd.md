# `fd`

Relays a descriptor this process did not open: a socket a supervisor accepted, a
pipe a parent set up, a device a launcher opened with privileges tocat does not
have.

```console
$ tocat fd:3,accepted tcp:backend:8080
```

That is socket activation. Something else listened, accepted and started tocat
with the connection on descriptor 3; tocat relays it and never binds anything.

## What the descriptor may be

| It is                          | You get                                            |
| ------------------------------ | -------------------------------------------------- |
| A stream socket                | A duplex byte stream                               |
| A datagram or seqpacket socket | Messages, with `messages`                          |
| A pipe or FIFO                 | One direction, whichever it was opened for         |
| A character device             | Duplex, one way, or messages, by how it was opened |
| A regular file or block device | One direction, at the offset it arrived with       |
| A listening socket             | An error                                           |
| A directory                    | An error                                           |

**A listening socket is refused.** Accepting from an inherited listener is a
different thing with a `fork` loop behind it, and making `fd:` guess which of
the two you meant would make it mean both. Pass the accepted connection.

## The directions come from the descriptor

tocat reads the access mode the descriptor was opened with, so it does not have
to be told. One opened read-only is a source, and using it as the sink is an
error naming the descriptor rather than a failed write later. A socket is duplex
and a regular file is one way whatever its access mode says, because two
directions sharing one file offset is never what anybody meant.

## Bytes or messages

`messages` says one read is one message. It is checked against the socket type
rather than trusted, so both halves of getting it wrong are refused at startup:

```console
$ tocat fd:3 -                      # a UDP socket here is an error: add messages
$ tocat fd:3,messages -             # a TCP socket here is an error: drop messages
```

The default is the byte stream because it is the conservative one, but the
mistake worth catching is the other way round. Reading a datagram socket as a
byte stream fuses every boundary it had, and nothing downstream can tell that it
happened.

On a character device there is nothing to check against, so `messages` is taken
at its word, exactly as [`chardev`](chardev.md) takes it.

Aliases: `message`, `datagram`, `dgram`.

## `accepted`, for the server side of a handshake

A layer over an endpoint has to know which side it is. Normally the transport
answers: `tls:` starts a handshake and `tls-listen:` answers one. An inherited
connection has no such transport, so say it:

```console
$ tocat 'fd:3,accepted,tls,cert=/etc/tls/cert.pem,keyfile=/etc/tls/key.pem' 'tcp:backend:8080'
```

Without `accepted` the layer would try to start a handshake with a peer that is
waiting for us to answer one, and the connection would hang until somebody timed
it out. With it, the layer is checked as the server side too, so a missing
`cert=` is an error at startup rather than a failure at the first byte.

A client layer over `fd:` needs `servername=`, since there is no address here
for the name to be taken from.

Aliases: `accept`, `server`.

## Options

| Option      | Default  | Description                                                     |
| ----------- | -------- | --------------------------------------------------------------- |
| `messages`  | off      | One read is one message. Aliases `message`, `datagram`, `dgram` |
| `accepted`  | off      | The connection was accepted for us, so layers answer handshakes |
| `name=TEXT` | `fd://N` | The label this endpoint is known by                             |

## What tocat does to the descriptor

**It duplicates it and works on the copy**, so ending the relay closes tocat's
descriptor and never yours. `fd:1` is a legitimate thing to write to, and
closing the process's own standard output on the way out would be a strange
thing to debug.

**It sets `O_NONBLOCK`, and puts it back.** The flag belongs to the open file
description rather than to the descriptor, so it is shared with every copy of it
including the ones held by whoever passed it over. Leaving it set is how their
next read comes back `EAGAIN` for no reason they can see.

**It leaves the offset alone** on a regular file. Whoever opened it is the one
who knows what the offset means.

**It resizes an inherited pipe** to [`buffer-size`](../buffers.md) where the
kernel allows, for the same reason [`stdio`](stdio.md) does: a pipe left at the
64 KiB default stalls its writer there however large the copy buffer is.

**It cannot restore a terminal.** A descriptor that turns out to be a terminal
is used with whatever settings it already has, and a warning says so. Cooked
mode eats control characters and truncates long lines, so use [`tty`](tty.md)
when the settings matter: that scheme applies them and puts back the ones it
found.

## What it will not do

A descriptor the kernel will not poll cannot be relayed as a socket, a pipe or a
character device, and the error says so. Regular files and block devices go to
the blocking path instead, the same one [`file`](file.md) uses, so those work.

There is no `retry` or `reconnect` here. A descriptor that fails cannot be
opened again: there is nothing to reopen and no way to ask its provider for
another.
