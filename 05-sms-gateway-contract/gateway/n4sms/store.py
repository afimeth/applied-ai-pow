"""Gateway state: SQLite (intents, ops, events, meta) + append-only metadata JSONL.

Full recipient and outbound text live in the `intents` row only while the intent is open
(drafted/authorized). They are wiped (set NULL) as soon as the intent is consumed, expired or
cancelled. receipts.jsonl / events.jsonl never contain a body or a full number.
"""
import json
import os
import sqlite3
import threading
import time

from .common import V, now_iso

SCHEMA = """
CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT);
CREATE TABLE IF NOT EXISTS intents(
  intent_id TEXT PRIMARY KEY, state TEXT NOT NULL, created_at REAL NOT NULL, expires_at REAL NOT NULL,
  recipient TEXT, text TEXT, recipient_ref TEXT NOT NULL, recipient_hint TEXT NOT NULL,
  text_ref TEXT NOT NULL, segments INTEGER NOT NULL, encoding TEXT NOT NULL, reason TEXT,
  binding TEXT NOT NULL, authorized_by TEXT, authorized_at REAL, auth_tty TEXT, auth_expires_at REAL,
  consumed_by TEXT);
CREATE TABLE IF NOT EXISTS ops(
  op_id TEXT PRIMARY KEY, intent_id TEXT NOT NULL UNIQUE, fingerprint TEXT NOT NULL,
  phase TEXT NOT NULL, state TEXT NOT NULL, error TEXT, submitted_at REAL NOT NULL,
  accepted_at REAL, sent_at REAL, delivered_at REAL, updated_at REAL NOT NULL,
  recipient_ref TEXT NOT NULL, reconciled_to TEXT, reconciled_at REAL);
CREATE TABLE IF NOT EXISTS events(
  event_id TEXT PRIMARY KEY, seq INTEGER NOT NULL, received_at TEXT, smsc_at TEXT,
  seen_at REAL NOT NULL, sender_ref TEXT, sender_kind TEXT, segments INTEGER, sensitive INTEGER,
  gap INTEGER NOT NULL DEFAULT 0, provenance TEXT);
CREATE INDEX IF NOT EXISTS ops_submitted ON ops(submitted_at);
CREATE INDEX IF NOT EXISTS events_seen ON events(seen_at);
"""


class Store:
    def __init__(self, state_dir):
        self.dir = state_dir
        os.makedirs(state_dir, mode=0o700, exist_ok=True)
        self.db = sqlite3.connect(os.path.join(state_dir, "sms.db"), check_same_thread=False,
                                  isolation_level=None)
        os.chmod(os.path.join(state_dir, "sms.db"), 0o600)
        self.db.row_factory = sqlite3.Row
        # DELETE journal + secure_delete: wiped recipient/text bytes are zeroed in the file and
        # never linger in a WAL (privacy test greps every state file for them)
        self.db.execute("PRAGMA journal_mode=DELETE")
        self.db.execute("PRAGMA secure_delete=ON")
        self.db.execute("PRAGMA synchronous=FULL")
        self.db.executescript(SCHEMA)
        self.lock = threading.RLock()
        self.receipts_path = os.path.join(state_dir, "receipts.jsonl")
        self.events_path = os.path.join(state_dir, "events.jsonl")

    # ------------------------------------------------------------ jsonl
    def _append(self, path, row):
        line = json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n"
        fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
        try:
            os.write(fd, line.encode())
            os.fsync(fd)
        finally:
            os.close(fd)

    def receipt(self, **row):
        row = {"v": V, "at": now_iso(), **row}
        self._append(self.receipts_path, row)
        return row

    def event_row(self, row):
        self._append(self.events_path, row)

    # ------------------------------------------------------------ meta
    def meta_get(self, k, default=None):
        r = self.one("SELECT v FROM meta WHERE k=?", (k,))
        return json.loads(r["v"]) if r else default

    def meta_set(self, k, v):
        self.q("INSERT INTO meta(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
                        (k, json.dumps(v)))

    # ------------------------------------------------------------ tx helper
    def tx(self):
        return _Tx(self)

    # one shared connection, many threads (socket handlers, inbox loop, op watchers):
    # every statement runs under the store RLock (tx() holds it for the whole transaction)
    def q(self, sql, args=()):
        with self.lock:
            return self.db.execute(sql, args)

    def one(self, sql, args=()):
        with self.lock:
            r = self.db.execute(sql, args).fetchone()
            return dict(r) if r else None

    def all(self, sql, args=()):
        with self.lock:
            return [dict(r) for r in self.db.execute(sql, args).fetchall()]

    def prune(self, days=90):
        cut = time.time() - days * 86400
        with self.tx():
            self.q("DELETE FROM events WHERE seen_at<?", (cut,))
            self.q("DELETE FROM intents WHERE created_at<? AND state IN ('expired','cancelled','consumed')", (cut,))


class _Tx:
    def __init__(self, s):
        self.s = s

    def __enter__(self):
        self.s.lock.acquire()
        self.s.db.execute("BEGIN IMMEDIATE")
        return self.s

    def __exit__(self, et, ev, tb):
        try:
            self.s.db.execute("COMMIT" if et is None else "ROLLBACK")
        finally:
            self.s.lock.release()
        return False
