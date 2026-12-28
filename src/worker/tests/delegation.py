"""Offline app-server and Claude Code peers used by delegation.rs."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time
import traceback


ROOT = Path(__file__).parent
CASE = (ROOT / "scenario").read_text()
ROLE = os.getenv("MARK_FIXTURE_ROLE")
ASTRA = "gpt-6.2-astra"
OPUS = "claude-opus-5-6"
THREAD = "0194f6b1-f965-715a-8fd3-ba5e21ea502a" if ROLE else "0194f6b1-f965-715a-8fd3-ba5e21ea502b"
TURN = "0194f6b1-f965-715a-8fd3-ba5e21ea5001"
SOURCE = "mark.delegation.v1"
CHECK = "All six keyboard paths passed"
REVIEW = "Give the toggle a two-pixel focus ring"
RECHECK = "The two-pixel ring appears after Tab"
SECOND = "The revised focus treatment is legible"


def record(message):
    with (ROOT / "events").open("a") as out:
        print(message, file=out)


def read(method=None):
    msg = json.loads(input())
    assert method is None or msg.get("method") == method, (method, msg)
    return msg


def send(**msg):
    print(json.dumps(msg), flush=True)


def reply(method, **result):
    send(id=read(method)["id"], result=result)


def event(method, **data):
    send(method=method, params=dict(threadId=THREAD, turnId=TURN, **data))


def finish(text, goal=None):
    if CASE == "goal":
        if not ROLE:
            total = dict(inputTokens=720, cachedInputTokens=0, outputTokens=60, totalTokens=780)
            last = dict(inputTokens=360, outputTokens=30, totalTokens=390)
        elif TURN.endswith("1"):
            total = last = dict(inputTokens=30, cachedInputTokens=6, outputTokens=10, totalTokens=40)
        else:
            total = dict(inputTokens=50, cachedInputTokens=10, outputTokens=15, totalTokens=65)
            last = dict(inputTokens=20, cachedInputTokens=4, outputTokens=5, totalTokens=25)
        for _ in range(2):
            event("thread/tokenUsage/updated", tokenUsage=dict(
                last=last, total=total, modelContextWindow=32_000 if ROLE else 64_000))
    event("item/completed", item=dict(id="reply", type="agentMessage", phase="final_answer", text=text))
    if goal:
        event("thread/goal/updated", goal=dict(goal, status="complete", tokensUsed=780, timeUsedSeconds=12))
    send(method="turn/completed", params=dict(threadId=THREAD, turn=dict(id=TURN, status="completed")))


def codex():
    global TURN
    reply("initialize", userAgent="codex-cli/0.172.0")
    read("initialized")
    switched = ROLE and (ROOT / "switched").exists()
    email = "other@example.invalid" if switched else "codex-mark@example.invalid"
    reply("account/read", account=dict(type="chatgpt", email=email, planType="plus"))
    efforts = [dict(reasoningEffort=e) for e in ("high", "medium")]
    reply("model/list", data=[dict(model=ASTRA, supportedReasoningEfforts=efforts, inputModalities=["text", "image"])])
    if switched:
        # A changed account must never receive the saved session or follow-up.
        if sys.stdin.readline():
            record("exposed child session")
        return
    r = read()
    resumed = r["method"] == "thread/resume"
    p = r["params"]
    effort = "medium" if ROLE else "high"
    assert p["model"] == ASTRA and p["config"]["model_reasoning_effort"] == effort
    assert p["config"]["model_post_turn_compact_threshold_percent"] == 80
    assert p["approvalPolicy"] == "never" and p["sandbox"] == "danger-full-access"
    assert p["cwd"] == os.getcwd() and p["runtimeWorkspaceRoots"] == [os.getcwd()]
    if resumed:
        assert p["threadId"] == THREAD and p["excludeTurns"]
    else:
        assert r["method"] == "thread/start" and p["environments"][0]["environmentId"] == "local"
        tools = {t["name"] for t in p.get("dynamicTools") or []}
        if ROLE:
            assert not tools.intersection({"mark_delegate", "mark_message"})
        else:
            assert {"mark_delegate", "mark_message"} <= tools
            assert p["threadSource"] == SOURCE
    thread = dict(id=THREAD, cwd=os.getcwd(), modelProvider="openai", status=dict(type="idle"))
    if not ROLE and CASE != "legacy":
        thread["threadSource"] = SOURCE
    send(id=r["id"], result=dict(
        thread=thread,
        sandbox=dict(type="dangerFullAccess"), model=ASTRA, modelProvider="openai",
        reasoningEffort=effort, cwd=os.getcwd(), approvalPolicy="never", approvalsReviewer="user"))
    if CASE == "legacy" and resumed:
        record("legacy resume")
        if sys.stdin.readline():
            record("sent to legacy thread")
        return
    if CASE == "goal" and not ROLE:
        assert not resumed
        r = read()
        if r["method"] == "thread/goal/get":
            send(id=r["id"], result=dict(goal=None))
            r = read()
        assert r["method"] == "thread/goal/set", r
        p = r["params"]
        assert p["threadId"] == THREAD and p["tokenBudget"] is None
        assert p["origin"] == "user" and p["status"] == "active"
        assert "My outcome" in p["objective"] and "Run tests and review" in p["objective"]
        goal = dict(threadId=THREAD, objective=p["objective"], tokenBudget=p["tokenBudget"],
                    status="active", tokensUsed=0, timeUsedSeconds=0)
        record("goal")
        send(id=r["id"], result=dict(goal=goal))
        send(method="turn/started", params=dict(threadId=THREAD, turn=dict(id=TURN)))
        return lead(goal)
    if resumed:
        TURN = "0194f6b1-f965-715a-8fd3-ba5e21ea500" + ("3" if (ROOT / "handle").exists() else "2")
    r = read("turn/start")
    p = r["params"]
    assert p["model"] == ASTRA and p["effort"] == effort and p["threadId"] == THREAD
    assert p["cwd"] == os.getcwd() and p["environments"][0]["environmentId"] == "local"
    assert p["sandboxPolicy"]["type"] == "dangerFullAccess" and p["approvalPolicy"] == "never"
    assert len(p["input"]) == 1
    prompt = p["input"][0]["text"]
    send(id=r["id"], result=dict(turn=dict(id=TURN)))
    if ROLE:
        return tester(prompt, resumed)
    if CASE == "ordinary" and resumed:
        return followup(prompt)
    assert not resumed
    record("ordinary turn")
    if CASE == "legacy":
        return finish("Legacy answer")
    return lead()


def meet(other):
    # Neither specialist may finish until the other has received its brief.
    (ROOT / ROLE).touch()
    deadline = time.monotonic() + 10
    while not (ROOT / other).exists():
        assert time.monotonic() < deadline, "delegates did not run concurrently"
        time.sleep(0.01)


def tester(prompt, resumed):
    assert ROLE == "testing"
    assert "My outcome" not in prompt
    if resumed:
        assert "Retest after the fix" in prompt and REVIEW in prompt
        record("retested")
        return finish(RECHECK)
    assert "Exercise keyboard navigation" in prompt
    record("tested")
    if CASE == "stop":
        child = subprocess.Popen(["sleep", "120"], stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        (ROOT / "pids").write_text(f"{os.getpid()} {child.pid}")
    event("item/completed", item=dict(
        type="commandExecution", id="check", status="completed", command="check-keyboard",
        aggregatedOutput="Tab reached the toggle", cwd=os.getcwd(), exitCode=0))
    if CASE == "stop":
        r = read("turn/steer")
        p = r["params"]
        assert p["threadId"] == THREAD and p["expectedTurnId"] == TURN
        assert p["input"][0]["text"] == "Check Enter as well"
        record("tester steered")
        send(id=r["id"], result=dict(turnId=TURN))
        event("item/completed", item=dict(id="steered", type="agentMessage", text="Checking Enter"))
        r = read("turn/interrupt")
        assert r["params"] == dict(threadId=THREAD, turnId=TURN)
        return
    if CASE == "goal":
        meet("design_review")
    finish(CHECK)


def reviewer():
    def option(flag):
        return sys.argv[sys.argv.index(flag) + 1]

    assert option("--model") == OPUS and option("--effort") == "high"
    assert {"Read", "Write", "Edit", "Bash"} <= set(option("--tools").split(",")) and "--no-session-persistence" in sys.argv
    assert "--resume" not in sys.argv and "--allowedTools" in sys.argv
    hello = read()
    assert hello["request"]["subtype"] == "initialize"
    account = dict(email="reviewer-mark@example.invalid", subscriptionType="Claude Pro", apiProvider="firstParty")
    catalog = dict(claude_code_version="2.1.358", current_permission_mode="manual",
                   account=account, models=[dict(resolvedModel=OPUS, supportedEffortLevels=["high"])])
    send(type="control_response", response=dict(request_id=hello["request_id"], subtype="success", response=catalog))
    msg = read()
    blocks = msg["message"]["content"]
    assert msg["client_composed"] and len(blocks) == 1 and blocks[0]["type"] == "text"
    prompt = blocks[0]["text"]
    assert "My outcome" not in prompt
    again = "Review the rerun" in prompt
    if again:
        assert RECHECK in prompt and REVIEW in prompt
        record("reviewed again")
    else:
        assert "Critique the toggle" in prompt
        record("reviewed")
        meet("testing")
    session = "c6824479-1887-48e8-9073-6dd7b0a7fe8" + ("1" if again else "0")
    send(type="system", subtype="init", session_id=session, model=OPUS,
         cwd=os.getcwd(), permissionMode="manual", tools=["Read", "Edit", "Write", "Bash"], mcp_servers=[])
    send(type="result", subtype="success", session_id=session, is_error=False,
         result=SECOND if again else REVIEW, permission_denials=[],
         usage=dict(input_tokens=22, cache_read_input_tokens=5, output_tokens=13))


def call(number, tool="mark_delegate", *, repeat=None, **arguments):
    send(id=number, method="item/tool/call", params=dict(
        threadId=THREAD, turnId=TURN, namespace=None, tool=tool,
        callId=f"call_mark_{number if repeat is None else repeat}", arguments=arguments))


def result(success=True):
    r = read()
    item = r["result"]["contentItems"][0]
    assert item["type"] == "inputText"
    body = json.loads(item["text"])
    assert r["result"]["success"] is success, body
    assert body.get("agent_id") and body.get("answer") if success else body.get("error")
    return r["id"], body


def followup(prompt):
    handle = ROOT / "handle"
    if not handle.exists():
        assert "Run the keyboard checks" in prompt
        call(201, role="design_review", task="Critique the toggle")
        assert result(False)[0] == 201
        call(202, role="testing", task="Exercise keyboard navigation")
        number, tester = result()
        assert number == 202 and tester["answer"] == CHECK
        # A transport retry can carry a new RPC ID. Only the exact original
        # arguments may recover the report and neither retry may start a peer.
        call(203, repeat=202, role="testing", task="Exercise keyboard navigation")
        assert result() == (203, tester)
        call(204, repeat=202, role="testing", task="Exercise all features")
        assert result(False)[0] == 204
        handle.write_text(tester["agent_id"])
        return finish("Ran only requested checks")
    assert "Summarize the result" in prompt
    call(301, "mark_message", agent_id=handle.read_text(), message="Retest after the fix")
    assert result(False)[0] == 301
    call(302, role="testing", task="Exercise keyboard navigation")
    assert result(False)[0] == 302
    record("expired")
    finish("Follow-up stayed on the lead")


def lead(goal=None):
    call(101, role="testing", task="Exercise keyboard navigation")
    if CASE == "ordinary":
        assert result(False)[0] == 101
        return finish("No delegation authorized")
    if CASE == "busy":
        number, body = result(False)
        assert number == 101 and "slot" in body["error"].lower()
        return finish("No spare workers")
    if CASE == "stop":
        for line in sys.stdin:
            r = json.loads(line)
            if r.get("method") == "turn/interrupt":
                assert r["params"] == dict(threadId=THREAD, turnId=TURN)
                record("interrupted")
                return
        raise AssertionError("lead did not receive Stop")
    if CASE == "switch":
        _, child = result()
        (ROOT / "switched").touch()
        call(102, "mark_message", agent_id=child["agent_id"], message="Retest after the fix")
        number, body = result(False)
        assert number == 102 and "account" in body["error"].lower(), body
        return finish("The tester account changed")
    call(102, role="design_review", task="Critique the toggle")
    replies = dict([result(), result()])
    test, design = replies[101], replies[102]
    assert test["role"] == "testing" and test["answer"] == CHECK
    assert design["role"] == "design_review" and design["answer"] == REVIEW
    assert test["agent_id"] != design["agent_id"]
    for number, target, peer, message, expected in [
        (103, test, design, "Retest after the fix", RECHECK),
        (104, design, test, "Review the rerun", SECOND),
    ]:
        call(number, "mark_message", agent_id=target["agent_id"], message=message, include_from=peer["agent_id"])
        reply_id, body = result()
        assert reply_id == number and body["agent_id"] == target["agent_id"]
        assert body["role"] == target["role"] and body["answer"] == expected
    record("integrated")
    finish("Keyboard and design checks complete", goal)


try:
    assert Path.cwd() == ROOT / "repo"
    assert Path("owner.txt").read_text() == "unsaved by Git"
    if ROLE == "design_review":
        reviewer()
    else:
        codex()
except Exception:
    # The harness intentionally discards provider stderr.
    record(traceback.format_exc())
    raise
