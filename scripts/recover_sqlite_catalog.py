#!/usr/bin/env python3
"""Recover a separate store copy when indexes or triggers precede their owners."""

import argparse
import os
import sqlite3
import sys
import tempfile
from contextlib import closing
from pathlib import Path


def catalog(db):
    # The raw catalog is still queryable when normal schema parsing fails.
    # Read the physical rowids using stock SQLite. FrankenSQLite synthesizes
    # rowids for its SQL view of sqlite_master, hiding this particular defect.
    db.execute("PRAGMA writable_schema=ON")
    return db.execute(
        "SELECT rowid, type, name, tbl_name, rootpage, sql FROM sqlite_schema ORDER BY rowid"
    ).fetchall()


# SQLite identifiers are case-insensitive for ASCII only.
ASCII_FOLD = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")


def misplaced_objects(rows):
    owners = {
        name.translate(ASCII_FOLD): rid
        for rid, kind, name, *_ in rows if kind in ("table", "view")
    }
    return [
        (rid, kind, name, owner)
        for rid, kind, name, owner, _, _ in rows
        if kind in ("index", "trigger") and rid < owners.get(owner.translate(ASCII_FOLD), rid)
    ]


def check_output(path):
    # Old sidecars could be replayed against an otherwise good recovered file.
    if path.name.endswith(("-wal", "-shm", "-journal")):
        raise ValueError("Choose a database filename outside SQLite's sidecar namespace")
    for suffix in ("", "-wal", "-shm", "-journal"):
        if os.path.lexists(str(path) + suffix):
            raise ValueError(f"Output path or SQLite sidecar already exists: {path}{suffix}")


def read_only(path):
    db = sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)
    db.execute("PRAGMA trusted_schema=OFF")
    return db


def recover(source, output):
    if sqlite3.sqlite_version_info < (3, 38, 0):
        raise ValueError("SQLite 3.38 or later is required to inspect a malformed catalog")
    if output is not None:
        check_output(output)
    with closing(read_only(source)) as src:
        # Pin both the inspection and online backup to this committed snapshot.
        # mode=ro (without immutable=1) includes committed data in a live WAL.
        src.execute("BEGIN")
        rows = catalog(src)
        misplaced = misplaced_objects(rows)
        if not misplaced:
            if output is not None:
                raise ValueError("No misplaced indexes or triggers to repair")
            print("No misplaced indexes or triggers found.")
            return 0
        for rid, kind, name, owner in misplaced:
            print(f"{kind.capitalize()} {name!r} (catalog row {rid}) precedes its owner {owner!r}.")
        if output is None:
            return 1
        # Moving just an early trigger past a later sibling changes their
        # load order. Move each affected owner's complete trigger group in
        # the original catalog order, including triggers already after it.
        trigger_owners = {
            owner.translate(ASCII_FOLD) for _, kind, _, owner in misplaced if kind == "trigger"
        }
        moved_ids = {rid for rid, _, _, _ in misplaced}
        moved_ids.update(
            rid for rid, kind, _, owner, _, _ in rows
            if kind == "trigger" and owner.translate(ASCII_FOLD) in trigger_owners
        )
        with tempfile.TemporaryDirectory(dir=output.parent) as staging:
            copy = Path(staging) / "recovered.db"
            with closing(sqlite3.connect(copy)) as dst:
                src.backup(dst)
                dst.execute("PRAGMA trusted_schema=OFF")
                if catalog(dst) != rows:
                    raise ValueError("Copy and source catalogs differ before repair")
                # A standalone copy must carry every committed page in its main file.
                if dst.execute("PRAGMA journal_mode=DELETE").fetchone() != ("delete",):
                    raise ValueError("Could not produce a standalone journal-free database")
                with dst:
                    # Assign new rowids above every existing object; leave DDL,
                    # index B-trees, and all application tables untouched.
                    last = rows[-1][0]
                    if last > (2**63 - 1) - len(moved_ids):
                        raise ValueError("Catalog has insufficient unused rowids")
                    for i, rid in enumerate(sorted(moved_ids), 1):
                        cursor = dst.execute(
                            "UPDATE sqlite_schema SET rowid=? WHERE rowid=?", (last + i, rid)
                        )
                        if cursor.rowcount != 1:
                            raise ValueError("Expected exactly one catalog row to move")
            # A fresh ordinary connection must parse the repaired schema and
            # validate its data, indexes and constraints with writable_schema off.
            with closing(read_only(copy)) as checked:
                if checked.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
                    raise ValueError("Recovered copy failed SQLite integrity_check")
                if checked.execute("PRAGMA foreign_key_check").fetchone() is not None:
                    raise ValueError("Recovered copy failed SQLite foreign_key_check")
                after = catalog(checked)
                if misplaced_objects(after) or sorted(r[1:] for r in after) != sorted(r[1:] for r in rows):
                    raise ValueError("Recovered catalog failed the schema-preservation check")
            os.chmod(copy, 0o600)
            check_output(output)
            os.link(copy, output)  # atomic publication; refuses an existing destination
    print(f"Verified recovered database: {output}")
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    parser.add_argument("--output", type=Path, help="Publish the verified copy to a new file")
    args = parser.parse_args()
    try:
        return recover(args.database, args.output)
    except (sqlite3.Error, OSError, ValueError) as error:
        print(f"Catalog recovery failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
