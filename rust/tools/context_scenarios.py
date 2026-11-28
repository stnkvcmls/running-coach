"""Scenarios for rust/tools/gen_context_fixtures.py: database states and the operations run on them.

The seed database (perf/perf.db) has no heat, no custom zones, no check-ins, no coach memory, no
personal records, no cycling, ... so most branches of `app/coach/context.py` need a mutated copy.
A scenario writes plain SQL (`Writer.sql`), which is stored next to the fixtures and replayed by the
Rust test, and lists the operations (`Writer.op`). Extra users (`clone_user`) hold variants of the
athlete side by side in one database, so one scenario can cover many profile/data shapes.
"""
import json
import math
import random

REFS = [
    None, "2023-01-01", "2023-06-24", "2023-06-25", "2023-07-04", "2024-02-29", "2025-06-15", "2026-03-02",
    "2026-06-01", "2026-06-15", "2026-06-22", "2026-06-23", "2026-06-24", "2026-07-06", "2026-07-27",
    "2026-08-10", "2026-09-15", "2026-09-21", "2027-02-01",
]
TRIGGERS = ["chat", "activity", "weekly_review", "briefing", "daily_summary"]
TRIGGER_DATA = [
    "The athlete is conversing with the AI running coach.",
    "Interval Run (running)\nDate: 2026-06-23 10:20\nDistance: 9.22 km",
    "## Weekly Review (2026-06-16 to 2026-06-23)\n\n**Easy Run** — 5:42 /km ❤ café \U0001f3c3",
    "",
    "  trailing spaces and tabs\t \n",
    "CRLF\r\nline   separators   \x1f end",
]

Q = lambda v: "NULL" if v is None else (repr(v) if isinstance(v, (int, float)) and not isinstance(v, bool) else "'" + str(v).replace("'", "''") + "'")  # noqa: E731


def ref_ops(w, user_id=1, refs=REFS, offset=0):
    """`_build_context` over many reference dates, rotating trigger types and trigger text."""
    for k, ref in enumerate(refs):
        w.op(op="build", trigger_type=TRIGGERS[(k + offset) % len(TRIGGERS)], trigger_data=TRIGGER_DATA[(k + offset) % len(TRIGGER_DATA)],
             reference_date=ref, user_id=user_id)


def activity_ops(w, ids, user_id=1, flavours=("activity_for",)):
    for aid in ids:
        for f in flavours:
            w.op(op=f, user_id=user_id, activity_id=aid)


def seed(w):
    ref_ops(w)
    # every trigger text on one date, and the same date for each trigger type
    for k, t in enumerate(TRIGGER_DATA):
        w.op(op="build", trigger_type="chat", trigger_data=t, reference_date="2026-06-10", user_id=1)
    for t in TRIGGERS + ["mystery"]:
        w.op(op="build", trigger_type=t, trigger_data="x", reference_date="2026-06-23", user_id=1)
    # every activity of the seed, through the chat/job path
    activity_ops(w, range(1, 878))
    activity_ops(w, list(range(1, 878, 7)), flavours=("activity_nodb", "activity_bare"))
    # ids that do not resolve: absent, zero, negative, another user's
    activity_ops(w, [0, -1, 878, 99999, 2**40], flavours=("activity_for", "activity_nodb"))
    activity_ops(w, [1, 5, 877], user_id=2)
    # daily summaries
    for sid in list(range(1, 1096, 5)) + list(range(1060, 1096)):
        w.op(op="daily", summary_id=sid)
    for sid in (0, 5000):
        w.op(op="daily", summary_id=sid)
    for ref in REFS[1:] + [None]:
        w.op(op="profile", user_id=1, reference_date=ref)
        w.op(op="heat", user_id=1, reference_date=ref or "2026-06-23")
    w.op(op="profile", user_id=2, reference_date="2026-06-23")
    w.op(op="memory", user_id=1)
    w.op(op="zone_configs", user_id=1)
    w.op(op="zone_configs", user_id=2)
    w.op(op="zones")
    values = [0, 1, 5.99, 6.1, 6.4, 7.4, 8.1, 8.6, 9.7, 10.1, 11.5, 150.9, 151, 162.5, 163, 173, 173.5, 174, 184.99, 185, 190, 208, 240, 240.5, 241, 272, 273, 305, 306, 1e9, -3]
    for metric in ("cadence", "gct", "vert_osc", "vert_ratio", "nosuch"):
        for v in values:
            w.op(op="classify", metric=metric, value=v)


SCENARIOS = {
    # name: (frozen "now" of the original, builder)
    "seed": ("2026-06-23 18:30:00", seed),
}
