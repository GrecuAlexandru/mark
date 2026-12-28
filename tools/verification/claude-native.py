#!/usr/bin/env python3
"""Drive the installed Claude Code against six scripted Messages responses.

The parent offline test supplies Mark's normal CLI arguments and talks
directly to the CLI over stream-json. Only the executable, this script and
read-only /usr are mounted. All edits, client state and the loopback service
disappear with the namespace. No host configuration or login is needed.
"""

import argparse
import http.server
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import threading


MODEL = "claude-sonnet-4-6"
SUMMARY = "The child wrote proof.txt and the parent wrote second.txt."


def launch():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stdio", type=Path, required=True, metavar="CLAUDE")
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument("flags", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    cwd = args.checkout
    if not cwd.is_relative_to("/tmp") or cwd == Path("/tmp") or ".." in cwd.parts:
        parser.error("Supply an absolute disposable checkout path below /tmp")
    cli = args.stdio.resolve(strict=True)
    if not cli.is_file() or not os.access(cli, os.X_OK):
        parser.error("Supply an installed Claude Code executable")
    with cli.open("rb") as source:
        if source.read(4) != b"\x7fELF":
            parser.error("The fixture requires standalone Claude Code for Linux")
    if args.flags[:3] != ["--", "--restricted", "--strict-mcp-config"]:
        parser.error("Supply Mark's restricted Claude Code arguments after --")
    mounts = [
        "/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--new-session",
        "--clearenv", "--setenv", "PATH", "/client:/usr/bin", "--setenv", "HOME", "/home",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
        "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
        "--tmpfs", "/home", "--chdir", "/",
        "--ro-bind", str(Path(__file__).resolve()), "/fixture.py",
        "--ro-bind", str(cli), "/client/claude",
        "--", "/usr/bin/python3", "-I", "/fixture.py",
        os.readlink("/proc/self/ns/net"), str(cwd), *args.flags[1:],
    ]
    os.execve(mounts[0], mounts, {})


def respond(body, number):
    history = json.dumps(body["messages"])
    if number == 1 and "Verify the local project" in history:
        return "Agent", {"description": "Write local proof", "subagent_type": "general-purpose",
                         "prompt": "Create proof.txt in this checkout."}
    if number == 2 and "Create proof.txt in this checkout." in history:
        return "Bash", {"command": "echo proof > proof.txt && cat proof.txt",
                        "description": "Write local proof"}
    if number == 3 and Path("proof.txt").read_text() == "proof\n":
        return "text", "Child wrote proof"
    if number == 4 and "Child wrote proof" in history:
        return "Write", {"file_path": str(Path.cwd() / "second.txt"), "content": "second proof\n"}
    if number == 5 and Path("second.txt").read_text() == "second proof\n":
        # A summary can only reach the next request through the CLI's own
        # compaction flow. The harness never sees or injects this payload.
        return "text", f"<summary>{SUMMARY}</summary>"
    if number == 6 and SUMMARY in history:
        return "text", "Continued after compaction"
    raise RuntimeError(f"Unexpected Claude Code request {number}")


def stream(number, kind, content):
    # The fourth response approaches the 200k context limit. Claude Code
    # decides if and when to compact and whether to resume the active turn.
    counts = dict(input_tokens=198_000 if number == 4 else 200,
                  cache_read_input_tokens=0, cache_creation_input_tokens=0)
    message = dict(id=f"msg_{number}", type="message", role="assistant", model=MODEL,
                   stop_reason=None, stop_sequence=None, content=[],
                   usage=dict(**counts, output_tokens=1))
    yield dict(type="message_start", message=message)
    if kind == "text":
        block = dict(type="text", text="")
        delta = dict(type="text_delta", text=content)
    else:
        block = dict(type="tool_use", id=f"toolu_{number}", name=kind, input={})
        delta = dict(type="input_json_delta", partial_json=json.dumps(content))
    yield dict(type="content_block_start", index=0, content_block=block)
    yield dict(type="content_block_delta", index=0, delta=delta)
    yield dict(type="content_block_stop", index=0)
    stop = "end_turn" if kind == "text" else "tool_use"
    yield dict(type="message_delta", delta=dict(stop_reason=stop, stop_sequence=None),
               usage=dict(**counts, output_tokens=16))
    yield dict(type="message_stop")


class Messages(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        if (self.path.split("?")[0] != "/v1/messages" or not 0 < size < 2_000_000 or
                self.headers.get("Authorization") != "Bearer fixture" or "x-api-key" in self.headers):
            self.send_error(400)
            return
        body = json.loads(self.rfile.read(size))
        if body.get("model") != MODEL or body.get("stream") is not True:
            self.send_error(400)
            return
        self.server.calls += 1
        number = self.server.calls
        try:
            kind, content = respond(body, number)
        except (KeyError, OSError, RuntimeError):
            self.send_error(400, f"Unexpected request {number}")
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in stream(number, kind, content):
            self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())


def run_inside(host_net, checkout, *flags):
    if (os.readlink("/proc/self/ns/net") == host_net or
            socket.if_nameindex() != [(1, "lo")] or os.environ.get("HOME") != "/home"):
        raise RuntimeError("Refusing to start without network and home isolation")
    Path(checkout).mkdir(parents=True)
    os.chdir(checkout)
    subprocess.run(["git", "init", "-q", "-b", "main"], check=True)
    with http.server.HTTPServer(("127.0.0.1", 0), Messages) as server:
        server.calls = 0
        threading.Thread(target=server.serve_forever, daemon=True).start()
        # Use the documented custom gateway interface only inside this
        # namespace. There is no forwarding path and the token is a literal.
        os.environ.update(CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1",
                          CLAUDE_CODE_DISABLE_BACKGROUND_TASKS="1", ANTHROPIC_AUTH_TOKEN="fixture",
                          ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}")
        subprocess.run(["/client/claude", *flags], check=True, timeout=35)


if __name__ == "__main__":
    if __file__ == "/fixture.py":
        run_inside(*sys.argv[1:])
    else:
        launch()
