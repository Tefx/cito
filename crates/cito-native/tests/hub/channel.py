# purpose: Exercise the persistent HumanChannel wire protocol without external services.
# usage: python3 channel.py (spawned by native HubEngine regression tests)
# effects: Writes requests to frames.jsonl in the disposable plugin working directory.
# requires: Python 3 standard library.
import json
import os
import sys

settlement = sys.argv[1] if len(sys.argv) > 1 else 'omitted'
failed = set()
approval_cards = {}
for line in sys.stdin:
    request = json.loads(line)
    with open("frames.jsonl", "a", encoding="utf-8") as stream:
        stream.write(json.dumps(request) + "\n")
    op = request.get("op")
    if op == "shutdown":
        break
    if op == "configure":
        continue
    if op == "deliver_approval":
        approval_cards[request["approval_id"]] = request
    if op in ("deliver_approval", "on_approval_settled"):
        receipt = {key: request[key] for key in ("approval_id", "card_id", "external_chat_id", "external_user_id")}
        receipt.update(ok=True, op="approval_delivered" if op == "deliver_approval" else "approval_settled_ack",
                       external_message_ref=request.get("external_message_ref", "ref-" + request["card_id"]))
        print(json.dumps(receipt), flush=True)
        continue
    if op == "delivery_settled":
        if settlement != 'true':
            sys.exit('Unexpected delivery_settled operation')
        continue
    if op == "deliver":
        sid = request["signal"]["signal_id"]
        ok = sid != "fail-once" or sid in failed
        failed.add(sid)
        reply = {"op": "delivered", "delivery_id": request["delivery_id"], "ok": ok,
                 "external_msg_id": sid + "-2", "external_msg_ids": [sid + "-1", sid + "-2"]}
        if settlement != 'omitted':
            reply['acknowledge_settlement'] = settlement == 'true'
    elif op == "format_pair":
        reply = {"op": "rpc_result", "req_id": request["req_id"], "ok": True,
                 "instruction": "Send " + request["code"] + " to fixture-account",
                 "bot_username": "fixture-account"}
    elif op == "test":
        decision = request.get("approval_test")
        if decision is not None:
            approval_id = decision["approval_id"]
            if approval_id not in approval_cards:
                with open("frames.jsonl", encoding="utf-8") as stream:
                    for line in stream:
                        frame = json.loads(line)
                        if frame["op"] == "deliver_approval":
                            approval_cards[frame["approval_id"]] = frame
            card = approval_cards[approval_id]
            print(json.dumps({"op": "approval_decision", "card_id": card["card_id"],
                              "external_chat_id": card["external_chat_id"],
                              "external_user_id": card["external_user_id"], **decision}), flush=True)
        address = request.get("user_config", {}).get("address", "")
        if address.startswith("redeem:"):
            print(json.dumps({"op": "pair_redeem", "code": address.removeprefix("redeem:"),
                              "is_private_chat": True, "external_chat_id": "room",
                              "external_user_id": "alice", "display_label": "Alice",
                              "user_config_patch": {"address": "paired-room"}}), flush=True)
        if request.get("hub_config", {}).get("credential") == "invalid":
            reply = {"op": "rpc_result", "req_id": request["req_id"], "ok": False, "error": "Invalid token"}
        else:
            label = request.get("hub_config", {}).get("credential", "").split(":")[0]
            reply = {"op": "rpc_result", "req_id": request["req_id"], "ok": True,
                     "detail": "Fixture test succeeded", "service_label": "@" + label,
                     "pid": os.getpid()}
    else:
        continue
    print(json.dumps(reply), flush=True)
    if op == 'deliver' and sid == 'legacy-notification':
        print(json.dumps({'op': 'health', 'service_label': '@delivery_seen'}), flush=True)
