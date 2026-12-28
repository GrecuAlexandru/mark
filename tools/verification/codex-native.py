#!/usr/bin/env python3
"""Supply a real Codex app-server with scripted Responses in a Linux namespace.

The Rust offline tests drive its original stdin/stdout. Only the installed
executables and this script are mounted from the host, alongside read-only
/usr. The checkout path is a name in a private tmpfs, never a host mount.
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
import time


def launch():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--stdio", type=Path, required=True, metavar="CODEX")
    args.add_argument("--checkout", type=Path, required=True)
    mode = args.add_mutually_exclusive_group()
    mode.add_argument("--goals", dest="mode", action="store_const", const="goals",
                      help="Return numbered answers for testing continuation")
    mode.add_argument("--compact", dest="mode", action="store_const", const="compact",
                      help="Report 85%% of the reference context window on the first answer")
    mode.add_argument("--mcp", dest="mode", action="store_const", const="mcp",
                      help="Request two calls to one disposable local tool")
    mode.add_argument("--delegation", dest="mode", action="store_const", const="delegation",
                      help="Exercise Mark's parallel delegates and follow-ups inside a fresh goal")
    args.add_argument("--full", action="store_true",
                      help="Expect full access within this namespace for the child commands")
    args.set_defaults(mode="children")
    options = args.parse_args()
    binary = options.stdio.resolve(strict=True)
    checkout = options.checkout
    if not checkout.is_relative_to("/tmp") or checkout == Path("/tmp") or ".." in checkout.parts:
        args.error("Supply an absolute disposable checkout path below /tmp")
    if binary.name != "codex" or not binary.is_file():
        args.error("Supply the installed standalone codex executable")
    mounts = [
        "/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--new-session",
        "--clearenv", "--setenv", "PATH", "/client:/usr/bin",
        "--setenv", "HOME", "/home", "--setenv", "CODEX_HOME", "/state",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
        "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
        "--tmpfs", "/home", "--tmpfs", "/state", "--chdir", "/",
        "--ro-bind", str(Path(__file__).resolve()), "/fixture.py",
        "--ro-bind", str(binary), "/client/codex",
    ]
    for name in ("codex-exec-server", "codex-code-mode-host"):
        executable = binary.with_name(name)
        if executable.is_file():
            mounts.extend(["--ro-bind", str(executable), "/client/" + name])
    mounts.extend([
        "--", "/usr/bin/python3", "-I", "/fixture.py",
        os.readlink("/proc/self/ns/net"), str(checkout),
        options.mode,
        "full" if options.full else "prompt",
    ])
    os.execve(mounts[0], mounts, {})


def answer(text):
    return {"type": "message", "role": "assistant", "phase": "final_answer",
            "status": "completed", "content": [{"type": "output_text", "text": text}]}


def call(tool, key, **params):
    item = {"type": "function_call", "name": tool, "call_id": key,
            "arguments": json.dumps(params)}
    if tool != "exec_command":
        item["namespace"] = "mcp__local" if tool == "check" else "multi_agent_v1"
    return item


def delegation(request, number):
    # Astra exposes both tools through functions.exec. The installed client
    # runs the code in its own V8 host and assigns real nested call IDs.
    if request["model"] != "gpt-6.2-astra" or request["reasoning"]["effort"] != "high":
        return answer("Unexpected coordinator model or reasoning effort")
    inputs = request["input"]
    if number == 1:
        if not any(i.get("name") == "goal_objective" and
                   i["output"] == "Exercise both specialists" for i in inputs):
            return answer("Expected the goal to own the first request")
        tools = [i for i in inputs if i["type"] == "additional_tools"]
        if not all(name in str(tools) for name in ("mark_delegate", "mark_message")):
            return answer("Missing delegation tools")
        return {"type": "custom_tool_call", "namespace": "functions", "name": "exec",
                "call_id": "exchange", "input": """
const tasks = Promise.all([
    tools.mark_delegate({role: "testing", task: "Check keyboard behavior"}),
    tools.mark_delegate({role: "design_review", task: "Review control labels"})
])
await yield_control()
const [test, review] = (await tasks).map(value => JSON.parse(value))
const retest = JSON.parse(await tools.mark_message({
    agent_id: test.agent_id, message: "Verify the review suggestion", include_from: review.agent_id
}))
const recheck = JSON.parse(await tools.mark_message({
    agent_id: review.agent_id, message: "Recheck the test findings", include_from: test.agent_id
}))
text([test, review, retest, recheck])
"""}
    # A steer can return control to the model while the same cell is
    # still running. Continue the wait without repeating any assignment.
    output = next(i["output"] for i in reversed(inputs)
                  if i["type"] in ("custom_tool_call_output", "function_call_output")
                  and (i.get("call_id") or "").startswith(("exchange", "read-reports-")))
    if isinstance(output, str):
        line = output.splitlines()[0]
        if not line.startswith("Script running with cell ID "):
            return answer("Missing code-mode cell handle")
        return {"type": "function_call", "namespace": "functions", "name": "wait",
                "call_id": f"read-reports-{number}", "arguments": json.dumps({
                    "cell_id": line.split()[-1], "yield_time_ms": 20000})}
    # Read the actual nested outputs as seen by the coordinating model.
    try:
        replies = json.loads(output[-1]["text"])
        ids = [reply["agent_id"] for reply in replies]
        answers = [(reply["role"], reply["answer"]) for reply in replies]
    except (ValueError, KeyError, TypeError, IndexError, StopIteration):
        return answer("Missing delegation output")
    if len(set(ids)) != 2 or ids[:2] != ids[2:] or answers != [
        ("testing", "Tab order passed"), ("design_review", "Keep labels visible"),
        ("testing", "Visible labels verified"), ("design_review", "Findings incorporated")
    ]:
        return answer("Missing or crossed specialist replies")
    return answer("Both specialists exchanged findings")


def respond(request, mode, full, number):
    if mode == "compact":
        return answer("Original answer" if number == 1 else "Checkpoint summary")
    if mode == "goals":
        if number == 3:
            # Keep the first resumed turn open while the installed client
            # handles the steering request sent at turn/started.
            time.sleep(0.35)
        messages = [part.get("text") for item in request["input"] if item.get("role") == "user"
                    for part in item["content"]]
        marker = " Keyboard request received" if "Check keyboard navigation too" in messages else ""
        return answer(f"Goal report {number}{marker}")
    if mode == "delegation":
        return delegation(request, number)

    # Use the actual history for each agent. The two threads can interleave,
    # and parent turns can also receive subagent notification messages.
    inputs = request["input"]
    outputs = {item["call_id"]: item["output"] for item in inputs
               if item["type"] == "function_call_output"}
    if mode == "mcp":
        if "check-once" not in outputs:
            return call("check", "check-once")
        if "fixture ok" not in str(outputs["check-once"]):
            raise RuntimeError("The selected call failed")
        if "check-repeat" not in outputs:
            return call("check", "check-repeat")
        if "user rejected MCP tool call" not in str(outputs["check-repeat"]):
            raise RuntimeError("The second call did not require a separate decision")
        return answer("One tool call completed")

    messages = [part.get("text") for item in inputs if item.get("role") == "user"
                for part in item["content"]]
    children = ("alpha", "beta")
    for child in children:
        if f"Write {child}.txt" not in messages:
            continue
        command = f"write-{child}"
        if command not in outputs:
            return call("exec_command", command, cmd=f"echo {child} > {child}.txt && cat {child}.txt")
        if Path(f"{child}.txt").read_text() != child + "\n":
            raise RuntimeError("The child command failed")
        if child == "beta":
            if "write-proof" not in outputs:
                # The installed client translates this into a structured
                # fileChange even when a custom model exposes only a shell.
                patch = ("apply_patch <<'PATCH'\n*** Begin Patch\n"
                         "*** Add File: proof.txt\n+proof content\n*** End Patch\nPATCH")
                return call("exec_command", "write-proof", cmd=patch)
            if Path("proof.txt").read_text() != "proof content\n":
                raise RuntimeError("The structured edit failed")
        if child == "alpha":
            if "permission" not in outputs:
                if full:
                    # Outside the workspace, still entirely inside private tmpfs.
                    return call("exec_command", "permission",
                                cmd=("echo permission-check > /tmp/mark-native-marker"
                                     " && cat /tmp/mark-native-marker"))
                return call("exec_command", "permission", cmd="echo permission-check",
                            sandbox_permissions="require_escalated",
                            justification="Exercise permission denial.")
            if full:
                if Path("/tmp/mark-native-marker").read_text() != "permission-check\n":
                    raise RuntimeError("The child did not inherit full access")
            elif "rejected" not in outputs["permission"].lower():
                raise RuntimeError("Expected the test to decline the permission")
        return answer(f"{child} finished")

    for child in children:
        key = f"spawn-{child}"
        if key not in outputs:
            return call("spawn_agent", key, message=f"Write {child}.txt")
    for child in children:
        key = f"wait-{child}"
        if key not in outputs:
            agent = json.loads(outputs[f"spawn-{child}"])["agent_id"]
            return call("wait_agent", key, targets=[agent])
        if f"{child} finished" not in outputs[key]:
            raise RuntimeError("The parent did not receive the child result")
    return answer("Both children finished")


def stream(item, number, pressure):
    response_id = f"resp_{number}"
    item["id"] = f"item_{number}"
    yield {"type": "response.created", "response": {"id": response_id}}
    if item["type"] == "message":
        yield {"type": "response.output_item.added", "output_index": 0,
               "item": {**item, "status": "in_progress", "content": []}}
        yield {"type": "response.output_text.delta", "item_id": item["id"],
               "output_index": 0, "content_index": 0, "delta": item["content"][0]["text"]}
    yield {"type": "response.output_item.done", "output_index": 0, "item": item}
    usage = {"input_tokens": 174, "output_tokens": 16, "total_tokens": 190,
             "input_tokens_details": {"cached_tokens": 12},
             "output_tokens_details": {"reasoning_tokens": 8}}
    if pressure:
        # Model only the usage callback. The real client decides whether to
        # compact and sends a second request if it needs a summary.
        usage.update(input_tokens=219_624, total_tokens=219_640)
    yield {"type": "response.completed", "response": {"id": response_id, "usage": usage}}


class Responses(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        if self.path != "/v1/responses" or not 0 < size < 2_000_000 or "Authorization" in self.headers:
            self.send_error(400)
            return
        with self.server.lock:
            self.server.calls += 1
            count = self.server.calls
        if count > 16:
            self.send_error(400, "Unexpected extra model calls")
            return
        body = json.loads(self.rfile.read(size))
        item = respond(body, self.server.mode, self.server.full, count)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in stream(item, count, self.server.mode == "compact" and count == 1):
            self.wfile.write(f"data: {json.dumps(event)}\n\n".encode())


def mcp_config():
    # Match the extension's nested stdio sandbox. It receives only this script
    # and Python's runtime. Its /tmp is independent of the client checkout.
    command = [
        "--unshare-all", "--die-with-parent", "--new-session", "--clearenv",
        "--setenv", "PATH", "/usr/bin", "--setenv", "HOME", "/tmp",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/lib64", "/lib64",
        "--symlink", "usr/lib", "/lib", "--proc", "/proc", "--dev", "/dev",
        "--tmpfs", "/tmp", "--ro-bind", "/fixture.py", "/tool.py",
        "--chdir", "/tmp", "--", "/usr/bin/python3", "-I", "/tool.py",
    ]
    return ('mcp_servers={local={command="/usr/bin/bwrap",args=' + json.dumps(command)
            + ',enabled_tools=["check"],default_tools_approval_mode="prompt",'
              'startup_timeout_sec=6,tool_timeout_sec=30}}')


def mcp_server():
    if "CODEX_HOME" in os.environ or Path("/home").exists() or Path("/state").exists():
        raise RuntimeError("MCP server did not start in its private sandbox")
    calls = 0
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        method = request["method"]
        if method == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"],
                      "serverInfo": {"name": "local", "version": "1.0"},
                      "capabilities": {"tools": {}}}
        elif method == "tools/list":
            result = {"tools": [{"name": "check", "description": "Check the fixture",
                                 "inputSchema": {"type": "object", "properties": {}}}]}
        elif method == "tools/call":
            if request["params"]["name"] != "check" or calls:
                raise RuntimeError("Only one check call is authorized")
            calls += 1
            result = {"content": [{"type": "text", "text": "fixture ok"}]}
        else:
            result = {}
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)


def run_inside(host_net, checkout, mode, permissions):
    if (os.readlink("/proc/self/ns/net") == host_net or
            socket.if_nameindex() != [(1, "lo")] or
            os.environ.get("HOME") != "/home" or os.environ.get("CODEX_HOME") != "/state"):
        raise RuntimeError("Refusing to start without network and home isolation")
    Path(checkout).mkdir(parents=True)
    os.chdir(checkout)
    subprocess.run(["git", "init", "-q", "-b", "main"], check=True)
    subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                    "commit", "-qm", "fixture", "--allow-empty"], check=True)

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Responses) as server:
        server.mode = mode
        server.full = permissions == "full"
        server.lock = threading.Lock()
        server.calls = 0
        threading.Thread(target=server.serve_forever, daemon=True).start()
        # Match harness::codex_arguments except for the local test provider.
        config = [
            'forced_login_method="chatgpt"', 'model_provider="fixture"',
            'mcp_servers={}', 'features.apps=false', 'features.multi_agent=true',
            'features.skill_mcp_dependency_install=false', 'skills.include_instructions=false',
            'skills.bundled.enabled=false', 'cloud.skills.enabled=false',
            'features.plugins=false', 'features.goals=false', 'features.hooks=false',
            'sandbox_workspace_write.writable_roots=[]',
            'sandbox_workspace_write.exclude_slash_tmp=true',
            'sandbox_workspace_write.exclude_tmpdir_env_var=true',
        ]
        if mode in ("goals", "delegation"):
            config.append('features.goals=true')
        if mode == "mcp":
            config.append(mcp_config())
        provider = dict(name="Fixture", wire_api="responses",
                        base_url=f"http://127.0.0.1:{server.server_port}/v1",
                        supports_websockets=False, requires_openai_auth=False,
                        request_max_retries=0, stream_max_retries=0)
        config.extend(f"model_providers.fixture.{key}={json.dumps(value)}"
                      for key, value in provider.items())
        command = ["/client/codex", "app-server", "--listen", "stdio://"]
        for flag in config:
            command.extend(["-c", flag])
        # Do not proxy or rewrite any of the app-server's RPC traffic.
        subprocess.run(command, check=True, timeout=45)


if __name__ == "__main__":
    if __file__ == "/tool.py":
        mcp_server()
    elif __file__ == "/fixture.py":
        run_inside(*sys.argv[1:])
    else:
        launch()
