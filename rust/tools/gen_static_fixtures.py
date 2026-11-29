"""Write rust/app/src/routes/static_fixtures.jsonl: what the REAL Python functions answer for the inputs the Rust
static file server must reproduce (routes/pyhttp.rs, routes/mime.rs, routes/files.rs unit tests replay the file).

  kind "parsedate"  email.utils.parsedate(s)                       -> 9-tuple or null (If-Modified-Since)
  kind "range"      FileResponse._parse_range_header(h, size)       -> ranges / malformed text / unsatisfiable
  kind "stat"       Last-Modified and ETag of a (sec, nsec, size)   (os.stat's float mtime, formatdate, md5)
  kind "mime"       mimetypes.MimeTypes().guess_type(name)[0]       (the builtin tables: see gen_mime_table.py)
  kind "path"       os.path.normpath(os.path.join(*rest.split("/"))) with POSIX paths (StaticFiles.get_path)

  .venv2/Scripts/python.exe rust/tools/gen_static_fixtures.py [--check]
Deterministic (fixed seed), so `--check` can fail a stale file.
"""
import hashlib
import json
import mimetypes
import posixpath
import random
import sys
from email.utils import formatdate, parsedate
from pathlib import Path

from starlette.responses import FileResponse, MalformedRangeHeader, RangeNotSatisfiable

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rust" / "app" / "src" / "routes" / "static_fixtures.jsonl"
BIG = 1 << 62


def num(v):
    return v if abs(v) < BIG else "big"


def parsedate_cases(rnd):
    fixed = [
        "Sun, 29 Nov 2026 05:48:19 GMT", "Thu, 01 Jan 2099 00:00:00 +0100", "Thu, 01 Jan 1999 00:00:00 GMT",
        "garbage", "", " ", "2099-01-01", "Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994",
        "6 Nov 1994 08:49:37 GMT", "Nov 6 1994 08:49:37", "Sun,29 Nov 2026 05:48:19 GMT", "29 Nov 26 05:48",
        "29 Nov 69 05:48:19", "29 Nov 68 05:48:19", "29 November 2026 05.48.19", "29 Nov 2026 05.48", "29 Nov 2026 05.48.19.1",
        "29 Nov 2026 5:48:19 -0000", "29 Nov 2026 05:48:19-0500", "29 Nov 2026 05:48:19+0100", "29-Nov-2026 05:48:19 GMT",
        "Sun, 29 Nov 2026 05:48:19,", "29, Nov 2026 05:48:19", "Nov 29, 2026 05:48:19", "29 Nov 2026, 05:48:19",
        "29 Nov 2026 05:48:19 +01:00", "29 Nov 99999999999999999999999 05:48:19", "29 Nov 2026 05:48:19 EST",
        "Mon, 1 Jan 2000 0:0:0 UT", "1 may 2000 1:2:3", "1 MAY 2000 1:2:3 z", "1 Jan 2000 1:2", "1 Jan 2000 1:2:3:4",
        "1 Jan 2000", "1 Jan", "Jan", ",", ",,", "Sun,", "Sun, ", "29 Nov 2026 05:48:19 GMT extra", "29 Nov \u00b22026 05:48:19",
        "29 Nov 2\u00b2 05:48:19", "\xa029 Nov 2026 05:48:19\x85GMT", "29\x1cNov\x1c2026\x1c05:48:19", "+29 Nov 2026 05:48:19",
        "-29 Nov 2026 05:48:19", "1_0 Nov 2026 05:48:19", "1__0 Nov 2026 05:48:19", "29 Nov 2026 05:48:1_9",
        "a, 29 Nov 2026 05:48:19", "x,29 Nov 2026 05:48:19", "Sun,Mon,29 Nov 2026 05:48:19",
    ]
    tokens = ["Sun,", "Sun", "Thu,", "thu", "29", "6", "06", "1", "99", "0", "Nov", "nov", "NOV", "November", "may", "Jan",
              "2026", "1994", "94", "05:48:19", "5:8:9", "05:48", "05.48.19", "GMT", "UTC", "EST", "+0100", "-0500", "-0000",
              "x", ",", "-", "06-Nov-94", "29-Nov-2026", ":", "1:2:3:4", "\xa0", "99999999999999999999", "1_0", "+5", "-5"]
    out = list(fixed)
    for _ in range(900):
        n = rnd.randint(1, 7)
        out.append(rnd.choice([" ", " ", " ", "  ", "\t", ", "]).join(rnd.choice(tokens) for _ in range(n)))
    # near-valid dates: one field varied at a time
    for _ in range(600):
        day = rnd.choice(["29", "1", "01", "31", "0", "32", "6", "x", "1_0", "+3"])
        month = rnd.choice(["Nov", "nov", "NOV", "November", "may", "May", "Foo", "13", "Sept"])
        year = rnd.choice(["2026", "26", "69", "68", "100", "1999", "0", "99999999999999999999", "20x6", "+2026", "2026,"])
        clock = rnd.choice(["05:48:19", "5:8:9", "05:48", "05.48.19", "05.48", "24:00:00", "99:99:99", "05:48:19,", "a:b:c", "05:48:19.5"])
        zone = rnd.choice(["GMT", "UTC", "+0100", "-0500", "-0000", "EST", "bogus", "", "+01:00"])
        weekday = rnd.choice(["Sun,", "Sun", "Thu,", "xyz,", "", "Sunday,"])
        fields = [weekday, day, month, year, clock, zone]
        if rnd.random() < 0.2:
            fields[1], fields[2] = fields[2], fields[1]
        if rnd.random() < 0.15:
            fields[3], fields[4] = fields[4], fields[3]
        out.append(" ".join(f for f in fields if f))
    return out


def range_cases(rnd):
    fixed = [
        "bytes=0-9", "bytes=5-", "bytes=-5", "bytes=0-0,2-4", "bytes=0-4,3-8,20-22", "bytes=3-1", "bytes=9999-", "bytes=-0",
        "bytes=-", "bytes=", "items=0-5", "bytes", "BYTES = 0-3", " bytes=0-3, 5-6", "bytes=abc-def",
        "bytes=0-99999999999999999999999", "bytes=00-02", "bytes=1-2-3", "", "=", "=0-3", "bytes=0-3,", "bytes=,0-3",
        "bytes=5-4", "bytes=0-1,0-1", "bytes=2-3,0-1", "bytes=0-1,5-6,3-4", "bytes=0-5,2-3", "bytes=4-6,0-2,1-5",
        "bytes=--5", "bytes=5--", "bytes=0 - 3", "bytes=0-3 5-6", "bytes=99999999999999999999999-", "bytes=-99999999999999999999999",
        "\xa0bytes\xa0=0-3", "bytes=0-3=4-5", "bytes=1-1,1-1,1-1",
    ]
    tokens = ["0", "1", "5", "9", "10", "1005", "1006", "-", ",", " ", "abc", "99999999999999999999", "00"]
    out = list(fixed)
    for _ in range(700):
        out.append("bytes=" + "".join(rnd.choice(tokens) for _ in range(rnd.randint(1, 8))))
    return out


def stat_cases(rnd):
    out = [(1764395299, 123456700, 1006), (1764395299, 999999600, 1838), (1764395299, 999999400, 5), (0, 0, 0), (1, 1, 1),
           (1764395299, 0, 3366), (1764395299, 500000, 1), (1764395299, 1500, 1), (1764395299, 100, 1), (1764395299, 999999950, 2)]
    for _ in range(80):
        out.append((rnd.randint(86400, 4_000_000_000), rnd.choice([0, 100 * rnd.randint(0, 9_999_999), rnd.randint(0, 999_999_999)]),
                    rnd.randint(0, 5_000_000)))
    return out


def mime_names():
    db = mimetypes.MimeTypes()
    names = ["sw.js", "index.html", "x.JS", "x.Js", "x.map", "x.woff2", "x", ".js", ".hidden", "a.b.c", "x.tar.gz", "x.TAR.GZ",
             "x.tgz", "x.TGZ", "x.tz", "x.svgz", "x.SVGZ", "x.tbz2", "x.txz", "x.gz", "x.Z", "x.z", "x.bz2", "x.xz", "x.br", "x.json",
             "x.webmanifest", "x.css", "x.png", "x.ico", "x.svg", "x.txt", "x.", "..", "...js", "a.d/b", "x.js.gz", "x.html.br", "x.mjs",
             "x.jpeg", "x.JPG", "icon-192.png", "manifest.json", "ActivitiesView-BjZLFJZd.css", "x.csv", "x.xml", "x.pdf", "x.wasm"]
    for ext in db.types_map[True]:
        names += [f"f{ext}", f"F{ext.upper()}", f"dir.d/f{ext}"]
    return names


def path_cases():
    return [
        "/", "//", "/sw.js", "//sw.js", "/sw.js/", "/a/../sw.js", "/./sw.js", "/../sw.js", "/../../etc/passwd", "/a/b/../../../x",
        "/a//b", "/a/./b/.", "/..", "/../static/sw.js", "/a/..", "/.", "/%2e%2e/x", "/x\n", "/a\\b", "/a/b/", "/ /x", "/...", "/.../x",
        "///x", "//../x", "/x//", "/./.", "/a/./../b", "/a/../../b", "/\u00e9/x", "/\ufffd", "/a:b", "/C:/x",
    ]


def render():
    rnd = random.Random(20261129)
    lines = []
    for s in parsedate_cases(rnd):
        t = parsedate(s)
        lines.append({"kind": "parsedate", "in": s, "out": None if t is None else [num(v) for v in t]})
    for h in range_cases(rnd):
        for size in (0, 1, 10, 1006):
            try:
                r = FileResponse._parse_range_header(h, size)
                out = {"ranges": [[s, e] for s, e in r]}
            except MalformedRangeHeader as exc:
                out = {"malformed": exc.content}
            except RangeNotSatisfiable as exc:
                out = {"unsatisfiable": exc.max_size}
            lines.append({"kind": "range", "in": h, "size": size, "out": out})
    for sec, nsec, size in stat_cases(rnd):
        mtime = sec + 1e-9 * nsec  # posixmodule.c fill_time: `sec + 1e-9*nsec`
        etag = '"' + hashlib.md5(f"{mtime}-{size}".encode(), usedforsecurity=False).hexdigest() + '"'
        lines.append({"kind": "stat", "sec": sec, "nsec": nsec, "size": size, "mtime_repr": str(mtime),
                      "last_modified": formatdate(mtime, usegmt=True), "etag": etag})
    db = mimetypes.MimeTypes()
    for name in mime_names():
        lines.append({"kind": "mime", "in": name, "out": db.guess_type(name)[0]})
    for rest in path_cases():
        lines.append({"kind": "path", "in": rest, "out": posixpath.normpath(posixpath.join(*rest.split("/")))})
    return "".join(json.dumps(line, ensure_ascii=True, separators=(",", ":")) + "\n" for line in lines)


if __name__ == "__main__":
    text = render()
    if "--check" in sys.argv:
        if not OUT.exists() or OUT.read_text(encoding="utf-8") != text:
            sys.exit("rust/app/src/routes/static_fixtures.jsonl is stale: run rust/tools/gen_static_fixtures.py")
        print("static fixtures up to date")
    else:
        OUT.write_text(text, encoding="utf-8", newline="\n")
        print(f"{OUT}: {text.count(chr(10))} lines")
