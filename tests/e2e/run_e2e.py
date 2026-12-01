import json
import os
import sys
import time
import urllib.request

BASE_URL = os.environ.get("MATRIX_TEST_URL", "http://127.0.0.1:8008")
TEST_USER = "@tester:e2e.local"
KNOWN_KUSAMA_ADDRESS = "FUfBKr2pDxKrxmExGp4hjU6St4BDgffzKcyAqv6pruGnez1"
COMMAND_EVENT_IDS = set()


def request(method, path, payload=None):
    data = None
    headers = {}
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["content-type"] = "application/json"
    req = urllib.request.Request(BASE_URL + path, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=5) as response:
        return json.loads(response.read().decode("utf-8"))


def messages():
    return request("GET", "/_test/messages")["messages"]


def wait_for_bot_initial_sync():
    deadline = time.time() + 90
    while time.time() < deadline:
        state = request("GET", "/_test/state")
        # The bot intentionally ignores the first sync response so it does not
        # answer stale room history. New test events are safe after this point.
        if state["sync_count"] >= 1:
            return
        time.sleep(1)
    raise AssertionError("bot did not complete initial Matrix sync")


def send_command(body, thread_root=None):
    before = len(messages())
    content = {"msgtype": "m.text", "body": body}
    if thread_root is not None:
        content["m.relates_to"] = {
            "rel_type": "m.thread",
            "event_id": thread_root,
            "is_falling_back": True,
            "m.in_reply_to": {"event_id": thread_root},
        }
    event = request("POST", "/_test/events", {"content": content, "sender": TEST_USER})
    COMMAND_EVENT_IDS.add(event["event_id"])
    return before, event["event_id"]


def wait_for_new_response(after_count, predicate, label):
    deadline = time.time() + 180
    last_messages = []
    while time.time() < deadline:
        current = messages()
        last_messages = current
        for message in current[after_count:]:
            body = message["body"]
            if body.startswith("Error:"):
                raise AssertionError(f"{label}: bot returned error: {body}")
            if predicate(body):
                print(f"[ok] {label}: {body.splitlines()[0]}", flush=True)
                return message
        time.sleep(2)
    raise AssertionError(f"{label}: timed out; messages={last_messages!r}")


def assert_command(label, command, predicate, thread_root=None):
    offset, event_id = send_command(command, thread_root)
    message = wait_for_new_response(offset, predicate, label)
    relation = message["content"].get("m.relates_to", {})
    assert relation.get("m.in_reply_to", {}).get("event_id") == event_id, message
    if thread_root is None:
        assert relation.get("rel_type") != "m.thread", message
    else:
        assert relation.get("rel_type") == "m.thread", message
        assert relation.get("event_id") == thread_root, message
    return message


def assert_no_response(label, body):
    offset, event_id = send_command(body)
    time.sleep(5)
    replies = [
        message
        for message in messages()[offset:]
        if message["content"].get("m.relates_to", {}).get("m.in_reply_to", {}).get("event_id")
        == event_id
    ]
    if replies:
        raise AssertionError(f"{label}: expected no bot response; new={replies!r}")
    print(f"[ok] {label}: no response", flush=True)


def contains_all(*fragments):
    return lambda body: all(fragment in body for fragment in fragments)


def assert_automatic_threads(root):
    current = messages()
    roots = [
        message for message in current
        if "m.relates_to" not in message["content"]
    ]
    assert [message["event_id"] for message in roots] == [root["event_id"]], roots
    for message in current:
        if message["event_id"] == root["event_id"]:
            continue
        relation = message["content"].get("m.relates_to", {})
        reply_to = relation.get("m.in_reply_to", {}).get("event_id")
        if reply_to in COMMAND_EVENT_IDS:
            continue
        assert relation.get("rel_type") == "m.thread", message
        assert relation.get("event_id") == root["event_id"], message
        assert reply_to == root["event_id"], message
        assert relation.get("is_falling_back") is True, message
    print("[ok] automatic messages stay in the weekly thread", flush=True)


def main():
    request("GET", "/_test/health")
    # Keep startup sends: resetting here could erase the persisted weekly root.
    wait_for_bot_initial_sync()
    root = wait_for_new_response(
        0, lambda body: "!poi" in body, "weekly thread startup root"
    )
    assert "m.relates_to" not in root["content"], root
    assert root["event_id"], root
    assert_no_response("non-command Matrix message", "hello bot")
    assert_command("PoI needs media", "!poi", contains_all("reply to that media", "!poi <address>"))
    assert_command(
        "ping inside weekly thread",
        "!ping",
        lambda body: body.startswith("Pong!"),
        thread_root=root["event_id"],
    )

    cases = [
        (
            "ping command",
            "!ping",
            lambda body: body.startswith("Pong!"),
        ),
        (
            "head query through Chopsticks",
            "!head",
            lambda body: body.startswith("Head: ") and body != "Head: none",
        ),
        (
            "period summary through Chopsticks",
            "!period",
            contains_all("Voting", "Challenge"),
        ),
        (
            "defender query through Chopsticks",
            "!defender",
            lambda body: body.startswith("Defender:"),
        ),
        (
            "skeptics query through Chopsticks",
            "!skeptics",
            contains_all("Defender skeptic:", "Candidate skeptic:"),
        ),
        (
            "candidate list through Chopsticks",
            "!candidates",
            lambda body: body.startswith("Candidates"),
        ),
        (
            "candidate miss through Chopsticks",
            f"!candidates {KNOWN_KUSAMA_ADDRESS}",
            contains_all("No candidate matching", KNOWN_KUSAMA_ADDRESS),
        ),
        (
            "intake countdown through Chopsticks",
            "!countdown",
            lambda body: body.startswith("Next intake in") and "at block" in body,
        ),
        (
            "member info through Chopsticks",
            f"!info {KNOWN_KUSAMA_ADDRESS}",
            contains_all("Member", "· Address:"),
        ),
        (
            "address ownership challenge",
            f"!set_address {KNOWN_KUSAMA_ADDRESS}",
            contains_all("Sign this exact UTF-8 message", "Nonce:", KNOWN_KUSAMA_ADDRESS),
        ),
        (
            "unsigned challenge does not link address",
            "!me",
            contains_all("No address linked yet"),
        ),
        (
            "cancel address challenge",
            "!unset_address",
            contains_all("No address link to remove"),
        ),
    ]

    for label, command, predicate in cases:
        assert_command(label, command, predicate)
    assert_automatic_threads(root)

    print("e2e passed")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(f"e2e failed: {error}", file=sys.stderr)
        sys.exit(1)
