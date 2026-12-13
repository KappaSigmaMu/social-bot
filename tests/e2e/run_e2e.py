from contextlib import closing
import http.client
import json
import os
import sys
import socket
import time
import urllib.request
import urllib.parse

BASE_URL = os.environ.get("MATRIX_TEST_URL", "http://127.0.0.1:8008")
CHAIN_URL = os.environ.get("CHAIN_TEST_URL", "http://127.0.0.1:8000")
TEST_USER = "@tester:e2e.local"
KNOWN_KUSAMA_ADDRESS = "FUfBKr2pDxKrxmExGp4hjU6St4BDgffzKcyAqv6pruGnez1"
COMMAND_EVENT_IDS = set()


def rpc(method, params):
    payload = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    req = urllib.request.Request(CHAIN_URL, data=payload, headers={"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=90) as response:
        result = json.load(response)
    assert "error" not in result, result
    return result["result"]


def relay_number():
    # twox128("ParachainSystem") ++ twox128("LastRelayChainBlockNumber").
    key = "0x45323df7cc47150b3930e2666b0aa313a2bca190d36bd834cc73a38fc213ecbd"
    return int.from_bytes(bytes.fromhex(rpc("state_getStorage", [key])[2:]), "little")


def rotate(round_number):
    relay = (relay_number() // 100_800 + 1) * 100_800
    members = [
        "5HGjWAeFDfFCWPsjFQdVV2Msvz2XtMktvgocEZcCj68kUMaw",
        "5CiPPseXPECbkjWCa6MnjNokrgYjMqmKndv2rSnekmSK2DjL",
        "5DAAnrj7VHTznn2AWBemMuyBwZWs6FNFjdyVXUeYum3PTXFy",
    ]
    # rotate_intake bumps RoundCount, which opens the next thread. Three members
    # and a previous defender also close the challenge, as on Kusama.
    rpc("dev_setStorage", [{
        "Society": {
            "Members": [[[member], {"rank": index, "strikes": 0, "index": index}]
                        for index, member in enumerate(members)],
            "MemberByIndex": [[[index], member] for index, member in enumerate(members)],
            "MemberCount": len(members),
            "Founder": members[0],
            "Head": members[0],
            "Defending": [members[1], members[2], {"approvals": 1, "rejections": 0}],
            "RoundCount": round_number - 1,
            "ChallengeRoundCount": round_number - 2,
            "NextChallengeAt": relay,
            "NextIntakeAt": relay,
        }
    }])
    rpc("dev_newBlock", [{"relayParentNumber": relay}])
    rpc("dev_newBlock", [{}])
    return wait_for_new_response(
        0, lambda body: body.startswith(f"ROUND {round_number}\n"),
        f"ROUND {round_number} root",
    )


class DockerConnection(http.client.HTTPConnection):
    def __init__(self):
        super().__init__("localhost", timeout=30)

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect("/var/run/docker.sock")


def restart_bot():
    initial_syncs = request("GET", "/_test/state")["initial_sync_count"]
    project = os.environ["COMPOSE_PROJECT_NAME"]
    filters = urllib.parse.quote(json.dumps({"label": [
        f"com.docker.compose.project={project}", "com.docker.compose.service=bot",
    ]}))
    with closing(DockerConnection()) as connection:
        connection.request("GET", f"/containers/json?filters={filters}")
        response = connection.getresponse()
        assert response.status == 200, response.read()
        containers = json.load(response)
        assert len(containers) == 1, containers
        connection.request("POST", f"/containers/{containers[0]['Id']}/restart?t=5")
        response = connection.getresponse()
        assert response.status == 204, response.read()
        response.read()
    deadline = time.time() + 90
    while time.time() < deadline:
        if request("GET", "/_test/state")["initial_sync_count"] > initial_syncs:
            print("[ok] bot restarted with its existing database", flush=True)
            return
        time.sleep(1)
    raise AssertionError("restarted bot did not complete initial sync")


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


def wait_for_new_response(after_count, predicate, label, reply_to=None):
    deadline = time.time() + 180
    last_messages = []
    while time.time() < deadline:
        current = messages()
        last_messages = current
        for message in current[after_count:]:
            if reply_to is not None:
                relation = message["content"].get("m.relates_to", {})
                if relation.get("m.in_reply_to", {}).get("event_id") != reply_to:
                    continue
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
    message = wait_for_new_response(offset, predicate, label, reply_to=event_id)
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


def is_edit(message):
    return message["content"].get("m.relates_to", {}).get("rel_type") == "m.replace"


def assert_automatic_threads(expected_roots):
    current = messages()
    roots = [message for message in current if "m.relates_to" not in message["content"]]
    assert [message["event_id"] for message in roots] == [
        root["event_id"] for root in expected_roots
    ], roots
    root_ids = {root["event_id"] for root in roots}
    active_root = None
    for message in current:
        if "m.relates_to" not in message["content"]:
            active_root = message["event_id"]
            continue
        relation = message["content"]["m.relates_to"]
        if is_edit(message):
            # Header edits only ever replace a round root, without pinging anyone.
            assert relation.get("event_id") in root_ids, message
            assert message["content"]["m.new_content"]["m.mentions"] == {}, message
            continue
        reply_to = relation.get("m.in_reply_to", {}).get("event_id")
        assert relation.get("rel_type") == "m.thread", message
        assert relation.get("event_id") == active_root, message
        if reply_to not in COMMAND_EVENT_IDS:
            assert reply_to == active_root, message
            assert relation.get("is_falling_back") is True, message
    print("[ok] one root per round; all updates stay in their round's thread", flush=True)


def main():
    request("GET", "/_test/health")
    wait_for_bot_initial_sync()
    startup = wait_for_new_response(0, lambda body: body.startswith("ROUND "), "startup round root")
    startup_round = int(startup["body"].split("\n", 1)[0].removeprefix("ROUND "))
    assert "Updates for this round will be added to this thread." in startup["body"], startup
    restart_bot()
    assert_command("ping after startup restart", "!ping", lambda body: body.startswith("Pong!"), startup["event_id"])
    assert_automatic_threads([startup])
    root = rotate(startup_round + 1)
    assert "m.relates_to" not in root["content"], root
    assert root["event_id"], root
    assert_no_response("non-command Matrix message", "hello bot")
    assert_no_response("non-moderator !poi", "!poi")
    assert_no_response("removed !period", "!period")
    assert_command(
        "ping inside challenge thread",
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
            "round countdown through Chopsticks",
            "!countdown",
            lambda body: body.startswith(f"ROUND {startup_round + 1} ends") and "at block" in body,
        ),
        (
            "member info through Chopsticks",
            f"!info {KNOWN_KUSAMA_ADDRESS}",
            contains_all("Member", "· Address:"),
        ),
        (
            "link address without a signature",
            f"!set_address {KNOWN_KUSAMA_ADDRESS}",
            contains_all("Linked", KNOWN_KUSAMA_ADDRESS, TEST_USER),
        ),
        (
            "linked address shows in !me",
            "!me",
            contains_all("Member", "· Address:"),
        ),
        (
            "remove address link",
            "!unset_address",
            contains_all("Removed address link"),
        ),
    ]

    for label, command, predicate in cases:
        assert_command(label, command, predicate, thread_root=root["event_id"])
    assert_automatic_threads([startup, root])

    restart_bot()
    assert_command("ping after restart", "!ping", lambda body: body.startswith("Pong!"), root["event_id"])
    rpc("dev_newBlock", [{}])
    assert_automatic_threads([startup, root])

    second = rotate(startup_round + 2)
    assert second["event_id"] != root["event_id"]
    assert_command(
        "countdown in the new round", "!countdown",
        lambda body: body.startswith(f"ROUND {startup_round + 2} ends"), second["event_id"],
    )
    assert_automatic_threads([startup, root, second])

    restart_bot()
    assert_command("ping after second restart", "!ping", lambda body: body.startswith("Pong!"), second["event_id"])
    assert_automatic_threads([startup, root, second])

    print("e2e passed")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(f"e2e failed: {error}", file=sys.stderr)
        sys.exit(1)
