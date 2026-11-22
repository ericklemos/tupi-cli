import errno
import fcntl
import json
import os
import pathlib
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time


AGENT = r"""
import json, os, sys
with open(os.environ["ACP_SPAWN_LOG"], "a") as f:
    f.write(os.path.basename(sys.argv[0]) + "\n")
for line in sys.stdin:
    message = json.loads(line)
    method = message["method"]
    if method == "initialize":
        result = {"protocolVersion": 1}
    elif method == "session/new":
        assert message["params"]["mcpServers"][0]["name"] == "tupi-docs"
        result = {"sessionId": "s"}
    elif method == "session/prompt":
        result = {"stopReason": "end_turn"}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"""


class Terminal:
    def __init__(self, binary, cwd, env, *args):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(cwd)
            os.execve(binary, [binary, *args], env)
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 115, 0, 0))
        self.content = b""

    def __enter__(self):
        return self

    def __exit__(self, *_):
        os.write(self.fd, b"\x03")
        until = time.monotonic() + 1
        while time.monotonic() < until:
            pid, _ = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                break
            time.sleep(0.02)
        else:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
        os.close(self.fd)

    def send(self, text):
        os.write(self.fd, text.encode())

    def expect(self, text):
        until = time.monotonic() + 6
        while text.encode() not in self.content and time.monotonic() < until:
            if select.select([self.fd], [], [], 0.15)[0]:
                try:
                    self.content += os.read(self.fd, 32768)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
        assert text.encode() in self.content, (text, self.content[-3000:])


binary = sys.argv[1]
with tempfile.TemporaryDirectory() as directory:
    root = pathlib.Path(directory)
    path, state, spawn = (root / "bin", root / "state", root / "spawn")
    path.mkdir()
    env = {
        **os.environ,
        "HOME": str(root),
        "PATH": str(path),
        "XDG_STATE_HOME": str(state),
        "ACP_SPAWN_LOG": str(spawn),
        "TERM": "xterm-256color",
    }
    with Terminal(binary, root, env) as terminal:
        terminal.expect("Nenhum ACP")
        terminal.expect("instale")
    assert not spawn.exists()

    for name in ("opencode", "codex-acp"):
        command = path / name
        command.write_text(f"#!{sys.executable}\n" + AGENT)
        command.chmod(0o700)

    with Terminal(binary, root, env) as terminal:
        terminal.expect("Nenhum ACP")
        terminal.expect("codex, opencode")
        assert not spawn.exists()
        terminal.send("/acp o")
        terminal.expect("/acp opencode")
        terminal.send("\t\r")
        terminal.expect("ativo: opencode")
    assert spawn.read_text().splitlines() == ["opencode"]

    with Terminal(binary, root, env) as terminal:
        terminal.expect("ativo: opencode")
    assert spawn.read_text().splitlines() == ["opencode", "opencode"]

    with Terminal(binary, root, env, "--agent", "codex") as terminal:
        terminal.expect("ativo: codex")
    assert spawn.read_text().splitlines() == ["opencode", "opencode", "codex-acp"]

    (path / "opencode").unlink()
    with Terminal(binary, root, env) as terminal:
        terminal.expect("Nenhum ACP")
        terminal.expect("indisponível")
        terminal.send("/acp ")
        terminal.expect("/acp codex")
    assert spawn.read_text().splitlines() == ["opencode", "opencode", "codex-acp"]
    help_output = subprocess.check_output([binary, "--help"], cwd=root, env=env, text=True)
    assert "/acp" in help_output
    assert not (root / "ai.project.json").exists()
    assert not (root / ".tupi" / "tupi.redb").exists()
