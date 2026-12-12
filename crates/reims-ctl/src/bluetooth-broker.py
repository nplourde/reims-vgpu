#!/usr/bin/env python3
"""reims-ctl's Bluetooth broker: opens a host Bluetooth controller's HCI user
channel for one user's VMs, which reims-ctl gives QEMU's usb-bt-hci
(reims-ctl's src/bluetooth.rs).

The kernel gives the user channel only to a process with CAP_NET_ADMIN in the
initial user namespace; reims-ctl and QEMU, in a rootless container or not,
seldom are. Run this as root on the host, outside any container:

    reims-ctl bluetooth-broker | sudo python3 -

or as the systemd service scripts/install-ctl.sh installs,
reims-ctl-bluetooth@UID.service. It serves the user sudo ran it for (SUDO_UID, or --uid) alone, on
/run/user/UID/reims-ctl-bluetooth.sock: a request is the line `hci N`, and the
answer the line `ok` with the channel passed beside it (SCM_RIGHTS), or
`error WHY`. The controller goes back to the host's Bluetooth stack when the
last holder of the channel, QEMU, closes it.
"""
import argparse
import array
import ctypes
import errno
import os
import socket
import struct
import sys
import time

AF_BLUETOOTH = 31
BTPROTO_HCI = 1
HCI_CHANNEL_USER = 1
HCIDEVDOWN = 0x400448CA  # _IOW('H', 202, int)

libc = ctypes.CDLL(None, use_errno=True)


def open_user_channel(index):
    fd = libc.socket(AF_BLUETOOTH, socket.SOCK_RAW | socket.SOCK_CLOEXEC, BTPROTO_HCI)
    if fd < 0:
        raise OSError(ctypes.get_errno(), "socket(AF_BLUETOOTH)")
    addr = struct.pack("=HHH", AF_BLUETOOTH, index, HCI_CHANNEL_USER)
    err = errno.EBUSY
    for _ in range(20):
        if libc.bind(fd, addr, len(addr)) == 0:
            return fd
        err = ctypes.get_errno()
        if err not in (errno.EBUSY, errno.EALREADY):
            break
        # the user channel binds only to a controller that is down
        libc.ioctl(fd, HCIDEVDOWN, ctypes.c_int(index))
        time.sleep(0.1)
    os.close(fd)
    raise OSError(err, f"hci{index}: {os.strerror(err)}")


def serve(conn, uid):
    creds = conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
    _, peer_uid, _ = struct.unpack("3i", creds)
    if peer_uid not in (uid, 0):
        conn.sendall(b"error this broker serves another user\n")
        return
    conn.settimeout(5)
    line = b""
    while not line.endswith(b"\n") and len(line) < 64:
        chunk = conn.recv(64)
        if not chunk:
            return
        line += chunk
    words = line.decode(errors="replace").split()
    if len(words) != 2 or words[0] != "hci" or not words[1].isdigit():
        conn.sendall(b"error a request is `hci N`\n")
        return
    index = int(words[1])
    try:
        fd = open_user_channel(index)
    except OSError as e:
        conn.sendall(f"error {e.strerror or e}\n".encode())
        return
    try:
        conn.sendmsg([b"ok\n"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [fd]))])
        print(f"gave hci{index} to uid {peer_uid}", flush=True)
    finally:
        os.close(fd)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--uid", type=int, default=int(os.environ.get("SUDO_UID", "-1")),
                    help="the user to serve (default: the one sudo ran this for)")
    a = ap.parse_args()
    if a.uid < 0:
        sys.exit("no user to serve: run it with sudo, or give --uid")
    if os.geteuid() != 0:
        sys.exit("run it as root: reims-ctl bluetooth-broker | sudo python3 -")

    path = f"/run/user/{a.uid}/reims-ctl-bluetooth.sock"
    print(f"reims-ctl's Bluetooth broker for uid {a.uid} on {path}", flush=True)
    srv = None
    try:
        while True:
            # The user's runtime directory is there only while they are logged in: listen
            # once it is, and again after a logout took it, and the socket, away.
            if srv is None or not os.path.exists(path):
                if srv is not None:
                    srv.close()
                    srv = None
                srv = listen(path, a.uid)
                if srv is None:
                    time.sleep(2)
                    continue
            try:
                conn, _ = srv.accept()
            except socket.timeout:
                continue
            with conn:
                try:
                    serve(conn, a.uid)
                except OSError as e:
                    print(f"a request failed: {e}", file=sys.stderr, flush=True)
    except KeyboardInterrupt:
        pass
    finally:
        if srv is not None:
            srv.close()
            try:
                os.unlink(path)
            except FileNotFoundError:
                pass


def listen(path, uid):
    """The broker's socket at `path`, the user's alone; None while their runtime
    directory is not there."""
    if not os.path.isdir(os.path.dirname(path)):
        return None
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(path)
    os.chown(path, uid, -1)
    os.chmod(path, 0o600)
    srv.listen(4)
    # accept wakes at least this often, to see the socket is still there
    srv.settimeout(2)
    print(f"listening on {path}", flush=True)
    return srv

if __name__ == "__main__":
    main()
