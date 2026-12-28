#!/usr/bin/env python3
"""Disposable child clients for the native Codex delegation regression.

The test starts one copy per child message with a cleared environment. Each
copy checks the real provider adapter's startup contract and consumes exactly
one assignment. No provider executable, account, checkout or network is used.
"""

import json
import os
import sys


def send(**message):
    print(json.dumps(message), flush=True)


def read(method=None):
    message = json.loads(input())
    if method:
        assert message["method"] == method
    return message


def testing():
    model = "gpt-6.2-astra"
    thread = "fixture-test-session"
    send(id=read("initialize")["id"], result={})
    read("initialized")
    send(id=read("account/read")["id"], result={
        "account": {"type": "chatgpt", "email": "tester@example.invalid"}})
    send(id=read("model/list")["id"], result={"data": [{
        "model": model, "supportedReasoningEfforts": [{"reasoningEffort": "medium"}]}]})

    start = read()
    params = start["params"]
    resume = start["method"] == "thread/resume"
    if resume:
        assert params["threadId"] == thread
    else:
        assert start["method"] == "thread/start"
    assert params["model"] == model and params["modelProvider"] == "openai"
    assert params["config"]["model_reasoning_effort"] == "medium"
    assert params["config"]["agents"]["enabled"] is False
    assert params["config"]["features"]["multi_agent"] is False
    assert params["config"]["features"]["multi_agent_v2"] is False
    assert not params.get("dynamicTools")
    assert params["cwd"] == os.getcwd() and params["sandbox"] == "danger-full-access"
    assert params["approvalPolicy"] == "never"
    sandbox = {"type": "dangerFullAccess"}
    send(id=start["id"], result=dict(
        thread={"id": thread}, model=model, modelProvider="openai", reasoningEffort="medium",
        cwd=os.getcwd(), sandbox=sandbox, approvalPolicy="never", approvalsReviewer="user"))

    turn = read("turn/start")
    params = turn["params"]
    assert params["threadId"] == thread and params["sandboxPolicy"] == sandbox
    assert params["model"] == model and params["effort"] == "medium"
    prompt = params["input"][0]["text"]
    assert "Exercise both specialists" not in prompt
    if resume:
        assert "Verify the review suggestion" in prompt and "Keep labels visible" in prompt
        answer = "Visible labels verified"
    else:
        assert "Check keyboard behavior" in prompt
        answer = "Tab order passed"

    ident = "retest" if resume else "test"
    send(id=turn["id"], result={"turn": {"id": ident}})
    send(method="item/completed", params=dict(
        threadId=thread, turnId=ident,
        item=dict(type="agentMessage", id="report", phase="final_answer", text=answer)))
    last = dict(inputTokens=14, outputTokens=6, cachedInputTokens=0, totalTokens=20)
    total = {k: v * (2 if resume else 1) for k, v in last.items()}
    send(method="thread/tokenUsage/updated", params=dict(
        threadId=thread, turnId=ident, tokenUsage=dict(last=last, total=total)))
    send(method="turn/completed", params=dict(
        threadId=thread, turn=dict(id=ident, status="completed")))


def design_review():
    def option(flag):
        return sys.argv[sys.argv.index(flag) + 1]

    model = "claude-opus-5-6"
    assert option("--model") == model and option("--effort") == "high"
    assert {"Read", "Write", "Edit", "Bash"} <= set(option("--tools").split(",")) and option("--disallowedTools") == "mcp__*,Agent,Task"
    assert "--no-session-persistence" in sys.argv and "--resume" not in sys.argv
    assert "--allowedTools" in sys.argv and "--dangerously-skip-permissions" not in sys.argv
    init = read()
    assert init["request"]["subtype"] == "initialize"
    hello = dict(claude_code_version="2.1.358", current_permission_mode="manual",
                 account=dict(subscriptionType="Claude Pro", apiProvider="firstParty",
                              email="reviewer@example.invalid"),
                 models=[dict(resolvedModel=model, supportedEffortLevels=["high"])])
    send(type="control_response", response=dict(
        request_id=init["request_id"], subtype="success", response=hello))
    message = read()
    assert message["type"] == "user" and message["client_composed"]
    [part] = message["message"]["content"]
    prompt = part["text"]
    assert "Exercise both specialists" not in prompt
    if "Recheck the test findings" in prompt:
        assert "Visible labels verified" in prompt and "Keep labels visible" in prompt
        answer = "Findings incorporated"
    else:
        assert "Review control labels" in prompt
        answer = "Keep labels visible"
    send(type="system", subtype="init", session_id="review-" + str(os.getpid()),
         model=model, cwd=os.getcwd(), permissionMode="manual", tools=["Read", "Edit", "Write", "Bash"], mcp_servers=[])
    send(type="assistant", message=dict(model=model, content=[dict(type="text", text=answer)]))
    send(type="result", subtype="success", is_error=False, result=answer,
         usage=dict(input_tokens=12, output_tokens=4), permission_denials=[])


if __name__ == "__main__":
    {"testing": testing, "design_review": design_review}[os.environ["MARK_FIXTURE_ROLE"]]()
