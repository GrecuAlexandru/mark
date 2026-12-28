#!/usr/bin/env python3
"""Drive the installed Claude Code against scripted Messages responses.

The parent offline test supplies Mark's normal CLI arguments and talks
directly to the CLI over stream-json. Only the executable, this script and
read-only /usr are mounted. All edits, client state and the loopback service
disappear with the namespace. No host configuration or login is needed.
"""

import argparse
import base64
import http.server
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
import threading


MODEL = "claude-sonnet-4-6"
REVIEW_MODEL = "claude-opus-5-6"
REVIEW_PROMPT = "/compact @/tmp/label-fixture.txt\nReview the focus treatment."
ORIGINAL = "/* owner adjustment */\noutline: none;\n"
ALTERNATIVE = "/* owner adjustment */\noutline: 2px solid currentColor;\n"
PROPOSAL = Path(".mark-proposal")
SUMMARY = "The child wrote proof.txt and the parent wrote second.txt."


def launch():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stdio", type=Path, required=True, metavar="CLAUDE")
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument("--review", choices=("text", "images", "proposal", "rejected"),
                        help="Exercise an Opus specialist or an isolated alternative")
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
        os.readlink("/proc/self/ns/net"), str(cwd), args.review or "ordinary", *args.flags[1:],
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


def review(body, number, mode, checkout):
    tools = {item["name"] for item in body.get("tools", [])}
    if (not {"Read", "Write", "Edit", "Bash"} <= tools or
            tools.intersection({"Agent", "Task"}) or body.get("mcp_servers")):
        raise RuntimeError("Expected project tools without nested delegation")
    if body.get("output_config", {}).get("effort") != "high":
        raise RuntimeError("The reviewer must use high effort")
    source = Path(checkout) / "control.css"
    output = Path(checkout).parent / "design-output-fixture" / source.name
    if number == 2 and "owner adjustment" in json.dumps(body["messages"]):
        if mode == "proposal":
            return "Write", {"file_path": str(Path(checkout) / PROPOSAL / source.name), "content": ALTERNATIVE}
        return "Edit", {"file_path": str(source), "old_string": "outline: none;",
                        "new_string": "outline: 2px solid currentColor;"}
    if number == 3 and mode == "proposal":
        if source.read_text() != ORIGINAL or output.read_text() != ALTERNATIVE:
            raise RuntimeError("The proposed replacement must be staged separately")
        return "Bash", {"command": "test ! -w control.css && test ! -w .git/HEAD && "
                                   "(git diff --no-index -- control.css .mark-proposal/control.css; test $? = 1)",
                        "description": "Check the proposed alternative against the read-only checkout"}
    if number == 3 and source.read_text() == ALTERNATIVE:
        return "Bash", {"command": "test ! -w .git/HEAD && git diff -- control.css",
                        "description": "Check the shared diff and protected Git metadata"}
    if number == 4 and "+outline: 2px solid currentColor;" in json.dumps(body["messages"]):
        if mode == "proposal":
            if source.read_text() != ORIGINAL or output.read_text() != ALTERNATIVE:
                raise RuntimeError("The checkout and private proposal changed unexpectedly")
            return "text", "Proposed an alternative"
        return "text", "Reviewed both captures" if mode == "images" else "Reviewed the brief"
    if number != 1 or "PRIVATE_FIXTURE_FILE" in json.dumps(body):
        raise RuntimeError("Unexpected Opus input or implicit file expansion")
    parts = [part for message in body["messages"] if message["role"] == "user"
             for part in message["content"]]
    if not any(part.get("text") == REVIEW_PROMPT for part in parts):
        raise RuntimeError("The slash command and file mention must arrive literally")
    sizes = []
    for part in parts:
        if part["type"] != "image":
            continue
        image = part["source"]
        if image["type"] != "base64" or image["media_type"] != "image/png":
            raise RuntimeError("Expected inline PNGs")
        png = base64.b64decode(image["data"], validate=True)
        if not png.startswith(b"\x89PNG\r\n\x1a\n") or len(png) < 24:
            raise RuntimeError("Missing PNG content")
        sizes.append(struct.unpack(">II", png[16:24]))
    if sizes != ([(32, 16), (16, 32)] if mode in ("images", "proposal") else []):
        raise RuntimeError("Unexpected review images or image order")
    return "Read", {"file_path": str(source)}


def stream(model, number, kind, content):
    # The fourth response approaches the 200k context limit. Claude Code
    # decides if and when to compact and whether to resume the active turn.
    counts = dict(input_tokens=198_000 if model == MODEL and number == 4 else 200,
                  cache_read_input_tokens=0, cache_creation_input_tokens=0)
    message = dict(id=f"msg_{number}", type="message", role="assistant", model=model,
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
        if body.get("model") != self.server.model or body.get("stream") is not True:
            self.send_error(400)
            return
        self.server.calls += 1
        number = self.server.calls
        if self.server.mode == "rejected":
            error = json.dumps({"type": "error", "error": {"type": "invalid_request_error",
                                "message": "Deliberately rejected fixture input"}}).encode()
            self.send_response(400)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(error)))
            self.end_headers()
            self.wfile.write(error)
            return
        try:
            if self.server.mode == "ordinary":
                kind, content = respond(body, number)
            else:
                kind, content = review(body, number, self.server.mode, self.server.checkout)
        except (KeyError, OSError, RuntimeError, ValueError, TypeError):
            self.send_error(400, f"Unexpected request {number}")
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in stream(self.server.model, number, kind, content):
            self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())


def run_inside(host_net, checkout, mode, *flags):
    if (os.readlink("/proc/self/ns/net") == host_net or
            socket.if_nameindex() != [(1, "lo")] or os.environ.get("HOME") != "/home"):
        raise RuntimeError("Refusing to start without network and home isolation")
    Path(checkout).mkdir(parents=True)
    os.chdir(checkout)
    subprocess.run(["git", "init", "-q", "-b", "main"], check=True)
    command = ["/client/claude", *flags]
    if mode != "ordinary":
        expected = {"--model": REVIEW_MODEL, "--effort": "high",
                    "--disallowedTools": "mcp__*,Agent,Task", "--permission-mode": "manual",
                    "--permission-prompt-tool": "stdio"}
        if ("--no-session-persistence" not in flags or
                any(f in flags for f in ("--resume", "--dangerously-skip-permissions")) or
                any(flags.count(f) != 1 or flags[flags.index(f) + 1] != v for f, v in expected.items())):
            raise RuntimeError("Expected a fresh local Opus specialist")
        # A real file for the literal @mention, outside the checkout.
        Path("/tmp/label-fixture.txt").write_text("PRIVATE_FIXTURE_FILE")
        Path("control.css").write_text("outline: none;\n")
        subprocess.run(["git", "add", "control.css"], check=True)
        Path("control.css").write_text(ORIGINAL)
        # Mirror Mark's Git mount inside the isolated namespace. All of these
        # paths, including the dirty source file, exist only in private tmpfs.
        git = str(Path.cwd() / ".git")
        mounts = []
        if mode == "proposal":
            output = Path(checkout).parent / "design-output-fixture"
            output.mkdir(mode=0o700)
            layer = output.parent / "mounts"
            (layer / PROPOSAL).mkdir(parents=True)
            mounts = ["--overlay-src", checkout, "--overlay-src", str(layer), "--ro-overlay", checkout,
                      "--bind", str(output), str(Path(checkout) / PROPOSAL)]
        command = ["/usr/bin/bwrap", "--die-with-parent", "--bind", "/", "/", "--dev", "/dev",
                   *mounts, "--ro-bind", git, git, "--chdir", checkout, "--", *command]
    with http.server.HTTPServer(("127.0.0.1", 0), Messages) as server:
        server.calls = 0
        server.mode = mode
        server.checkout = checkout
        server.model = MODEL if mode == "ordinary" else REVIEW_MODEL
        threading.Thread(target=server.serve_forever, daemon=True).start()
        # Use the documented custom gateway interface only inside this
        # namespace. There is no forwarding path and the token is a literal.
        os.environ.update(CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1",
                          CLAUDE_CODE_DISABLE_BACKGROUND_TASKS="1", ANTHROPIC_AUTH_TOKEN="fixture",
                          ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}")
        result = subprocess.run(command, timeout=35)
        if result.returncode != (1 if mode == "rejected" else 0):
            raise RuntimeError(f"Unexpected client exit status {result.returncode} in {mode}")
        # A single SDK message can try several API feature combinations
        # on HTTP 400. Every attempt is rejected before any tool is issued.
        valid_calls = server.calls >= 1 if mode == "rejected" else server.calls == 4
        if mode != "ordinary" and (not valid_calls or
                                   any(Path("/home/.claude/projects").rglob("*.jsonl"))):
            raise RuntimeError(f"Unexpected requests ({server.calls}) or stored review transcript in {mode}")


if __name__ == "__main__":
    if __file__ == "/fixture.py":
        run_inside(*sys.argv[1:])
    else:
        launch()
