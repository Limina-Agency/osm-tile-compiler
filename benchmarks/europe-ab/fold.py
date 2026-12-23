#!/usr/bin/env python3
"""Sums a compile's perf samples by stage, thread group and function.

    perf script -F comm,tid,time,event,ip,sym --no-inline -i DATA | c++filt |
      fold.py --start SECONDS --log COMPILE.stderr --json OUT.json

--start is the compile's start on the clock perf recorded with. COMPILE.stderr
announces the stages as "[  12.3s] Stage name". For each event the report has
every function's own samples and the samples with it anywhere on the stack.
Prints the largest as Markdown.
"""
import argparse, bisect, collections, json, re, sys

STAGE = re.compile(r"^\[ *([0-9.]+)s\] (.*)$", re.M)
# "omt-render-0  1234  5678.901234:  cpu-clock:" and "  55d0c1 symbol+0x12"
HEAD = re.compile(r"^(\S.*?)\s+(\d+)\s+(\d+\.\d+):\s+(?:\d+\s+)?(\S+?):\s*$")
HASH = re.compile(r"::h[0-9a-f]{16}$|\[[0-9a-f]{8,16}\]")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--start", type=float, required=True)
    p.add_argument("--log", required=True)
    p.add_argument("--json", required=True)
    p.add_argument("--top", type=int, default=45)
    args = p.parse_args()
    marks = [(float(t), name) for t, name in STAGE.findall(open(args.log, errors="replace").read())]
    times, names = [t for t, _ in marks], [name for _, name in marks]
    own, inside, totals = (collections.Counter() for _ in range(3))
    head, stack = None, []

    def close():
        if head is None:
            return
        comm, time, event = head
        k = bisect.bisect_right(times, time - args.start) - 1
        group = (event, names[max(k, 0)] if names else "all", re.sub(r"[-0-9]+$", "", comm))
        totals[group] += 1
        if stack:
            own[(*group, stack[0])] += 1
        for name in set(stack):
            inside[(*group, name)] += 1

    for line in sys.stdin:
        if match := HEAD.match(line):
            close()
            head, stack = (match[1], float(match[3]), match[4].split("/")[0]), []
        elif line.strip() and head:
            name = line.strip().split(" ", 1)[-1]
            stack.append(HASH.sub("", re.sub(r"\+0x[0-9a-f]+$", "", name)))
    close()

    rows = lambda counter: [[*key, n] for key, n in counter.most_common()]
    with open(args.json, "w") as f:
        json.dump({"totals": rows(totals), "self": rows(own), "inclusive": rows(inside)}, f)
    for event in sorted({key[0] for key in totals}):
        every = sum(n for key, n in totals.items() if key[0] == event)
        print(f"### {event}: {every} samples\n\n| stage | threads | share |\n|---|---|---|")
        for (e, stage, comm), n in totals.most_common():
            if e == event and n * 1000 >= every:
                print(f"| {stage} | {comm} | {n / every:.1%} |")
        for title, counter in (("Own time", own), ("With callees", inside)):
            print(f"\n{title}, share of all {event} samples:\n\n| stage | threads | function | share |\n|---|---|---|---|")
            shown = [(key, n) for key, n in counter.most_common() if key[0] == event and key[3] != "[unknown]"][: args.top]
            for (_, stage, comm, name), n in shown:
                print(f"| {stage} | {comm} | `{name[:150]}` | {n / every:.2%} |")
        print()


if __name__ == "__main__":
    main()
