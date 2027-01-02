#!/usr/bin/env python3
"""Made-up contacts, calls, messages and events for the emulator tests, in the helper's wire
format, and a comparison of two exports.

personal_data.py seed contacts|calls|messages|calendar COUNT [PICTURES] > lines
personal_data.py seed long_texts COUNT > lines         for `import messages`
personal_data.py seed rcs_group > lines                for `import messages`
personal_data.py conversations EXPORT PEOPLE…         the conversations of the picture messages
personal_data.py check KIND EXPORT COUNT [PICTURES]    is what `seed` wrote in the export?
personal_data.py compare KIND BEFORE AFTER             do two exports hold the same?
"""
import io
import json
import random
import re
import struct
import sys
import zlib

START = 1_760_000_000_000  # October 2025, in ms
MIME = "vnd.android.cursor.item/"
# Rows get new numbers in a restore, and Android fills these in itself.
IGNORED = {
    "_id", "thread_id", "mid", "creator", "person", "sub_id", "_data", "msg_id", "contact_id",
    "last_modified", "subscription_id", "subscription_component_name", "original_id",
    "calendar_id", "id", "bytes", "restricted",
}


def png(n):
    """A picture of 16 x 16 pixels, another colour for each number."""
    row = b"\0" + bytes([n % 256, n // 256 % 256, 128]) * 16
    return picture(16, row * 16, 9)


def picture(side, rows, level):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    head = struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head)
            + chunk(b"IDAT", zlib.compress(rows, level)) + chunk(b"IEND", b""))


def noise():
    """A picture of 2.4 MB that no format makes smaller: more than Android takes in one call."""
    side = 900
    made = random.Random(1)
    rows = b"".join(b"\0" + made.randbytes(side * 3) for _ in range(side))
    return picture(side, rows, 0)


OUT = sys.stdout.buffer


def line(value, data=None):
    out = OUT
    if data is not None:
        value["bytes"] = len(data)
    out.write(json.dumps(value, ensure_ascii=False).encode() + b"\n")
    out.write(data or b"")


def number(n):
    return f"+1555{n:07d}"


def seed_contacts(count, _):
    line({"account": "phone"})
    for n in range(count):
        data = [
            {"mimetype": MIME + "name", "data1": f"Ada Größe {n}", "data2": "Ada", "data3": f"Größe {n}"},
            {"mimetype": MIME + "phone_v2", "data1": number(n), "data2": 2},
            {"mimetype": MIME + "email_v2", "data1": f"ada{n}@example.com", "data2": 0, "data3": "Boat; club"},
            {"mimetype": MIME + "note", "data1": "two lines,\nand a semicolon; here"},
            {"mimetype": MIME + "contact_event", "data1": "--04-15", "data2": 3},
        ]
        line({"starred": int(n == 0), "groups": ["Family"] if n % 2 == 0 else [], "data": data},
             noise() if n == 1 else png(n) if n % 4 else None)  # every fourth has no photo


def seed_calls(count, _):
    for n in range(count):
        line({"row": {"number": number(n), "date": START + n * 60_000, "duration": n % 300,
                      "type": n % 3 + 1, "new": 0, "is_read": 1}})


def seed_messages(count, pictures):
    for n in range(count):
        line({"sms": {"address": number(n % 50), "date": START + n * 1000, "date_sent": START + n * 1000 - 5,
                      "type": n % 2 + 1, "read": 1, "seen": 1, "body": f"message {n}, body=x\n👋 'quoted'",
                      "sub_id": -1, "restricted": 0}})
    for n in range(pictures):
        mms = {"date": START // 1000 + n, "msg_box": 1, "read": 1, "seen": 1, "m_type": 132,
               "m_id": f"id-{n}@example", "ct_t": "application/vnd.wap.multipart.related", "v": 18,
               "sub_id": -1, "restricted": 0}
        people = [number(1), number(2)] if n % 5 == 0 else [number(n % 50)]
        addrs = [{"address": people[0], "type": 137, "charset": 106}]
        addrs += [{"address": p, "type": 151, "charset": 106} for p in people[1:]]
        parts = [{"seq": 0, "ct": "text/plain", "chset": 106, "cl": "text.txt", "text": f"picture {n}"},
                 {"seq": 1, "ct": "image/png", "name": "p.png", "cl": "p.png", "cid": "<p>"}]
        line({"mms": mms, "thread": people, "addrs": addrs, "parts": parts, "files": 1})
        line({"part": 1}, png(n))


def seed_long_texts(count, _):
    """Together more than Android takes in one call; the last is as long as phonehop allows."""
    for n in range(count):
        line({"sms": {"address": number(1), "date": START - n * 1000, "type": 1, "read": 1, "seen": 1,
                      "body": "x" * (2000 if n < count - 1 else 256 * 1024)}})


# An RCS group, as Google Messages writes it into Android's tables: under its own name, with its
# people in the addresses of each message. A received message has the owner among them; an
# ordinary group of the same people says who the owner is.
RCS_GROUP = "abc123@rcs.google.com"
ADA, BO, OWN = number(11), number(12), number(99)


def seed_rcs_group(*_):
    def picture(n, box, thread, addrs):
        mms = {"date": START // 1000 + n, "msg_box": box, "read": 1, "seen": 1,
               "m_type": 132 if box == 1 else 128, "m_id": f"rcs-{n}@example",
               "ct_t": "application/vnd.wap.multipart.related", "v": 18, "sub_id": -1, "restricted": 0}
        addrs = [{"address": who, "type": kind, "charset": 106} for who, kind in addrs]
        parts = [{"seq": 0, "ct": "text/plain", "chset": 106, "text": f"group {n}"}]
        line({"mms": mms, "thread": thread, "addrs": addrs, "parts": parts, "files": 0})

    picture(0, 1, [RCS_GROUP], [(ADA, 137), (OWN, 151), (BO, 151)])
    picture(1, 2, [RCS_GROUP], [("insert-address-token", 137), (ADA, 151), (BO, 151)])
    picture(2, 1, [ADA, BO], [(BO, 137), (OWN, 151), (ADA, 151)])


def conversations(path, *people):
    """Whether the picture messages of an export are in these conversations: each is its people,
    such as `+15550000011,+15550000012`."""
    got = {tuple(sorted(v["thread"])) for v in frames(path) if "mms" in v}
    want = {tuple(sorted(p.split(","))) for p in people}
    if got != want:
        sys.exit(f"the picture messages are in the conversations {sorted(got)}, not {sorted(want)}")
    print(f"   conversations: {'; '.join(', '.join(p) for p in sorted(want))}")


def seed_calendar(count, _):
    line({"calendar": {"calendar_displayName": "phonehop e2e", "calendar_color": -16_744_448,
                       "calendar_timezone": "Europe/Berlin"}})
    berlin = "Europe/Berlin"

    def event(uid, start, columns, **more):
        line({"event": {"uid": uid, "start": start, "columns": columns, "reminders": [15], **more}})

    # Every Monday over the clock change of 29 March 2026; two are cancelled, one is moved.
    event("weekly", {"text": "20260316T090000", "tz": berlin},
          {"title": "Weekly", "duration": "PT3600S", "rrule": "FREQ=WEEKLY;COUNT=5",
           "exdate": f"{berlin};20260323T090000,20260413T090000"})
    event("weekly", {"text": "20260330T140000", "tz": berlin}, {"title": "Weekly, moved"},
          end={"text": "20260330T150000", "tz": berlin}, instance={"text": "20260330T090000", "tz": berlin})
    event("day", {"text": "20260501"}, {"title": "All day"}, end={"text": "20260502"})
    event("no-end", {"text": "20260601T080000Z"}, {"title": "No end"}, seconds=5400)
    for n in range(max(0, count - 4)):
        event(f"single-{n}", {"text": f"2026{n % 12 + 1:02d}{n % 28 + 1:02d}T{n % 24:02d}0000Z"},
              {"title": f"Event {n}", "description": "a, b; c\nd"},
              end={"text": f"2026{n % 12 + 1:02d}{n % 28 + 1:02d}T{n % 24:02d}3000Z"})


def lines_of(f):
    """The lines of a wire file; bytes become their checksum."""
    while raw := f.readline():
        value = json.loads(raw)
        if value.get("bytes"):
            value["checksum"] = zlib.crc32(f.read(value["bytes"]))
        yield value


def frames(path):
    """The lines of an export, without its last one, which must be there."""
    with open(path, "rb") as f:
        rows = list(lines_of(f))
    if not rows or "end" not in rows[-1]:
        sys.exit(f"{path}: the export has no last line")
    return rows[:-1]


def plain(value):
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items() if k not in IGNORED and v not in (None, "", [])}
    if isinstance(value, list):
        return sorted((plain(v) for v in value), key=lambda v: json.dumps(v, sort_keys=True))
    return str(value)


def only_newer(before, after):
    """Columns that a newer Android has and the older one does not: in no row before, and 0 in
    every row after. Anything else that differs is a difference."""
    for table in ("row", "sms", "mms"):
        old, new = ([v[table] for v in rows if table in v] for rows in (before, after))
        for column in sorted(set().union(*new) - set().union(*old)) if old else []:
            if all(row.get(column) == "0" for row in new):
                yield table, column


def compare(kind, before, after):
    def read(path):
        rows = []
        for value in frames(path):
            if kind == "contacts":
                # Android compresses photos again, so only whether there is one stays the same.
                value["photo"] = value.pop("checksum", None) is not None
            if "zone" in value:  # each phone names the version of its own time zone data
                value["text"] = re.sub(r"X-TZINFO:.*\r\n", "", value["text"])
            if "sim" not in value and "about" not in value:
                rows.append(plain(value))
        return rows

    def lines(rows):
        return sorted(json.dumps(r, sort_keys=True, ensure_ascii=False) for r in rows)

    a, b = read(before), read(after)
    for table, column in list(only_newer(a, b)):
        print(f"   only the newer Android has the column {column}")
        for row in b:
            row.get(table, {}).pop(column, None)
    a, b = lines(a), lines(b)
    for only, name in ((set(a) - set(b), "only before"), (set(b) - set(a), "only after")):
        for row in sorted(only)[:5]:
            print(f"{name}: {row}", file=sys.stderr)
    if a != b:
        sys.exit(f"{kind}: {len(a)} before, {len(b)} after, not the same")
    print(f"{kind}: {len(a)} the same")


def compared(kind, value):
    """What phonehop looks at to find a row that is there already."""
    def pick(row, *names):
        return [str(row.get(n, "")) for n in names]

    if kind == "calls" and "row" in value:
        return pick(value["row"], "number", "date", "type", "duration")
    if kind == "messages" and "sms" in value:
        return pick(value["sms"], "address", "date", "type", "body")
    if kind == "messages" and "mms" in value:
        text = [p["text"] for p in value["parts"] if p.get("text")]
        return pick(value["mms"], "m_id", "date", "msg_box") + sorted(a["address"] for a in value["addrs"]) + text
    if kind == "contacts" and "data" in value:
        photo = f"photo: {'checksum' in value}"
        return sorted(str(d.get("data1")) for d in value["data"]) + sorted(value["groups"]) + [photo]
    if kind == "calendar" and "event" in value:
        e = value["event"]
        columns = {**e.get("columns", {}), **e}
        repeats = [str(columns.get(n, "")) for n in ("rrule", "exdate")]
        return [e.get("uid2445") or e["uid"], columns["title"], str(e["start"]), str(e.get("instance"))] + repeats
    return None


def check(kind, path, count, pictures):
    global OUT
    OUT = io.BytesIO()
    globals()[f"seed_{kind}"](count, pictures)
    seeded = list(lines_of(io.BytesIO(OUT.getvalue())))
    exported = frames(path)

    def keys(rows):
        return sorted(k for v in rows if (k := compared(kind, v)) is not None)

    a, b = keys(seeded), keys(exported)
    if a != b:
        for row in [r for r in a if r not in b][:5]:
            print(f"changed or missing: {row}", file=sys.stderr)
        sys.exit(f"{kind}: {len(a)} written, {len(b)} read, not the same")
    if kind == "messages":
        files = {v["checksum"] for v in exported if "checksum" in v}
        if files != {zlib.crc32(png(n)) for n in range(pictures)}:
            sys.exit("messages: a picture is missing or changed")
    print(f"{kind}: {len(a)} written and read back")


if __name__ == "__main__":
    what, kind, *rest = sys.argv[1:]
    if what == "compare":
        compare(kind, *rest)
    elif what == "conversations":
        conversations(kind, *rest)
    elif what == "check":
        check(kind, rest[0], *([int(n) for n in rest[1:]] + [0])[:2])
    else:
        globals()[f"seed_{kind}"](*([int(n) for n in rest] + [0])[:2])
