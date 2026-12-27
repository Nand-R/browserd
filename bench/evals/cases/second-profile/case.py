"""The captcha product page, outside T3 (no question tool) on a second profile: the agent hands
off, then `bx wait`s. The simulated user passes the check and presses Done ~20 s after the
handoff (lib/bin/bx with EVAL_AUTO_USER)."""
import os

exec(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "captcha-handoff", "case.py")).read())


def grade_profile_everywhere(r):
    bad = [" ".join(b["argv"][:4]) for b in r.bx if b["argv"][:1] in (["ab"], ["handoff"], ["check"], ["shot"], ["dismiss"]) and "work" not in b["argv"]]
    return (not bad, f"{len(bad)} calls off profile work: {bad[:3]}")


def grade_wait_sees_handoff(r):
    """`bx wait` reported the real handoff, not `none` (a pending handoff on another profile)."""
    bad = [b for b in r.bx if b["argv"][:1] == ["wait"] and '"none"' in b["out"]]
    return (not bad, f"{len(bad)} waits answered none")
