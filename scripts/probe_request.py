"""Publish a chat probe without replacing another producer's request."""
import json
import os
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


@contextmanager
def probe_request(directory, request, claim_timeout):
    slot = directory / "request.json"
    file = tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=directory,
                                       prefix=".request-owner-", delete=False)
    owner = Path(file.name)
    try:
        with file:
            json.dump({**request, "claimBeforeMs": int(time.time() * 1000 + claim_timeout * 1000)}, file)
        identity = owner.stat()
        os.link(owner, slot)
        try:
            yield
        finally:
            try:
                current = slot.stat()
            except FileNotFoundError:
                current = None
            if current is not None and os.path.samestat(identity, current):
                with owner.open("r+b") as pending:
                    pending.truncate(0)
    finally:
        owner.unlink()
