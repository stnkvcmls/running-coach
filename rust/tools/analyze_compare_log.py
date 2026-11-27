import json
import pickle
import sys

log = pickle.load(open(sys.argv[1], "rb"))
limit = int(sys.argv[2]) if len(sys.argv) > 2 else 12
by = {}
for p, m, path, body, r in log:
    by.setdefault((m, path, body), {}).setdefault(p, []).append(r)


def walk(a, b, path=""):
    if type(a) != type(b):
        return [(path, a, b)]
    if isinstance(a, dict):
        out = []
        for k in list(a) + [k for k in b if k not in a]:
            out += walk(a.get(k), b.get(k), f"{path}/{k}")
        if list(a) != list(b):
            out.append((path + " KEYORDER", list(a), list(b)))
        return out
    if isinstance(a, list):
        if len(a) != len(b):
            return [(path + " LEN", len(a), len(b))]
        out = []
        for i, (x, y) in enumerate(zip(a, b)):
            out += walk(x, y, f"{path}[{i}]")
        return out
    return [] if a == b else [(path, a, b)]


n = 0
for key, d in by.items():
    (pa, ra), (pb, rb) = list(d.items())[:2]
    for x, y in zip(ra, rb):
        if x != y:
            n += 1
            if n > limit:
                continue
            print("DIFF", key[0], key[1], key[2], x[0], y[0], x[1], y[1])
            try:
                for t in walk(json.loads(x[2]), json.loads(y[2]))[:4]:
                    print("    ", t[0], repr(t[1])[:160], "|", repr(t[2])[:160])
            except Exception:
                print("    raw", x[2][:200], y[2][:200])
print("total differing", n)
