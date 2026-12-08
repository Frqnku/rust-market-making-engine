#!/usr/bin/env python3
"""Emit offline protocol fixtures using hyperliquid-python-sdk==0.24.1."""

import json
from importlib.metadata import version

import msgpack
from eth_account import Account
from eth_account.messages import encode_typed_data
from eth_utils import keccak
from hyperliquid.utils.signing import (
    action_hash,
    construct_phantom_agent,
    l1_payload,
    order_request_to_order_wire,
    order_wires_to_order_action,
    sign_l1_action,
)
from hyperliquid.utils.types import Cloid


def main():
    assert version("hyperliquid-python-sdk") == "0.24.1"
    # Published generator scalar. This is a disposable offline fixture.
    signer = Account.from_key((1).to_bytes(32, "big"))
    cloid = "0x01020304050607081122334455667788"

    def order(is_buy, px, sz, reduce_only):
        return order_request_to_order_wire(dict(
            coin="BTC", is_buy=is_buy, limit_px=px, sz=sz,
            order_type={"limit": {"tif": "Alo"}}, reduce_only=reduce_only,
            cloid=Cloid.from_str(cloid),
        ), 3)

    buy = order(True, 99995, 0.0002, False)
    sell = order(False, 100005, 0.0003, True)
    vectors = [
        ("buy", order_wires_to_order_action([buy]), 0, None),
        ("sell", order_wires_to_order_action([sell]), 1_800_000_000_123, 1_800_000_005_000),
        ("modify-fixture", {"type": "modify", "oid": 123456, "order": sell}, 255, 256),
        ("cancel", {"type": "cancel", "cancels": [{"a": 3, "o": 123456}]}, 2**64 - 1, None),
        ("cancel-cloid", {"type": "cancelByCloid", "cancels": [{"asset": 3, "cloid": cloid}]},
         2**64 - 2, 2**64 - 1),
    ]
    out = []
    for name, action, nonce, expires in vectors:
        hashed = action_hash(action, None, nonce, expires)
        payload = l1_payload(construct_phantom_agent(hashed, False))
        typed = encode_typed_data(full_message=payload)
        digest = keccak(b"\x19" + typed.version + typed.header + typed.body)
        signature = sign_l1_action(signer, action, None, nonce, expires, False)
        recovered = Account.recover_message(
            typed, vrs=(signature["v"], int(signature["r"], 16), int(signature["s"], 16))
        )
        assert recovered == signer.address
        out.append(dict(
            name=name, nonce=nonce, expires=expires, msgpack=msgpack.packb(action).hex(),
            action_hash=hashed.hex(), digest=digest.hex(), signer=recovered.lower()
        ))
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()
