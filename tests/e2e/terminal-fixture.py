"""Loopback SSH fixture. Never execute commands or use host accounts."""
import asyncio
import json
import secrets
import sys
from pathlib import Path

import asyncssh

root = Path(sys.argv[1])
password = secrets.token_urlsafe(32)


def record(event):
    with (root / "events").open("a") as stream:
        print(event, file=stream)


class Console(asyncssh.SSHServerSession):
    def connection_made(self, chan):
        self.channel = chan

    def pty_requested(self, term_type, term_size, term_modes):
        return term_type == "xterm-256color" and min(term_size[:2]) > 0

    def shell_requested(self):
        return True

    def session_started(self):
        record("open")
        self.channel.write("fixture-ready\r\n")

    def terminal_size_changed(self, width, height, pixwidth, pixheight):
        if width and height:
            record("resize")

    def data_received(self, data, datatype):
        if data == "exit":
            self.channel.write("fixture-finished")
            self.channel.exit(0)
        else:
            self.channel.write("echo: " + data)

    def connection_lost(self, exc):
        record("closed")


class Server(asyncssh.SSHServer):
    def password_auth_supported(self):
        return True

    async def validate_password(self, user, supplied):
        if (root / "delay").exists():
            record("pending")
            await asyncio.sleep(2)
        record("auth")
        return user == "operator" and supplied == password

    def session_requested(self):
        return Console()


async def main():
    key = asyncssh.generate_private_key("ssh-ed25519")
    listener = await asyncssh.create_server(Server, "127.0.0.1", 0,
        server_host_keys=[key], line_editor=False)
    config = dict(port=listener.get_port(), pin=key.get_fingerprint(),
                  other=asyncssh.generate_private_key("ssh-ed25519").get_fingerprint(),
                  password=password)
    (root / "fixture.json").write_text(json.dumps(config))
    await listener.wait_closed()


asyncio.run(main())
