"""Hold one end of an isolated, predetermined Linux PPPoE session."""

import ctypes
import fcntl
import os
import signal
import socket
import struct
import sys

# Both test peers already agree on the session ID and MACs. No discovery,
# credentials or external PPP daemon. The kernel handles the actual datapath.
device, remote = sys.argv[1:]
pppox = socket.socket(24, socket.SOCK_STREAM, 0)  # AF_PPPOX, PX_PROTO_OE
address = struct.pack("=HI", pppox.family, 0) + struct.pack(
    "!H6s16s", 123, bytes.fromhex(remote), device.encode()
)
if ctypes.CDLL(None, use_errno=True).connect(pppox.fileno(), address, len(address)):
    err = ctypes.get_errno()
    raise OSError(err, os.strerror(err))

# Linux uapi/linux/ppp-ioctl.h (x86_64). The session ends when the FDs close.
unit = os.open("/dev/ppp", os.O_RDWR)
channel = os.open("/dev/ppp", os.O_RDWR)
index = fcntl.ioctl(pppox, 0x80047437, bytes(4))  # PPPIOCGCHAN
fcntl.ioctl(channel, 0x40047438, index)  # PPPIOCATTCHAN
number = fcntl.ioctl(unit, 0xC004743E, struct.pack("i", 0))  # PPPIOCNEWUNIT
fcntl.ioctl(channel, 0x4004743A, number)  # PPPIOCCONNECT
for protocol in (0x21, 0x57):  # IPv4, IPv6
    fcntl.ioctl(unit, 0x4008744B, struct.pack("ii", protocol, 0))  # PPPIOCSNPMODE
signal.pause()
