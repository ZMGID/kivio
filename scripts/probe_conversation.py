import json
import sqlite3
from contextlib import closing


def read_conversation(data_dir, conversation_id):
    base = data_dir / "conversations" / conversation_id
    path = base.with_suffix(".sqlite3")
    if path.exists():
        with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
            return json.loads(db.execute("SELECT payload FROM conversation_document").fetchone()[0])
    return json.loads(base.with_suffix(".json").read_text())
