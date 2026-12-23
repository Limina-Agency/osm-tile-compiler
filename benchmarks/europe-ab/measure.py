#!/usr/bin/env python3
"""Runs a command and records what it costs, stage by stage.

    measure.py --name NAME --out DIR --disk PATH -- COMMAND...

The command's CPU time, memory and the used space of PATH's filesystem are
sampled once a second. The splitter and the compiler both announce their
stages on stderr as "[  12.3s] Stage name", which is where the samples are cut.

Writes DIR/NAME.json (the measurements), DIR/NAME.stdout and DIR/NAME.stderr.
Exits with the command's own status. Linux only, standard library only.
"""
import argparse, json, os, re, subprocess, sys, time

STAGE = re.compile(r"^\[ *([0-9.]+)s\] (.*)$", re.M)
TICKS = os.sysconf("SC_CLK_TCK")


def cpu_model():
    with open("/proc/cpuinfo") as f:
        return next((line.split(":", 1)[1].strip() for line in f if line.startswith("model name")), "unknown")


def disk_used(path):
    s = os.statvfs(path)
    return (s.f_blocks - s.f_bfree) * s.f_frsize


def sample(pid):
    """CPU seconds, resident bytes and anonymous resident bytes, or None once it is gone."""
    try:
        with open(f"/proc/{pid}/stat") as f:
            fields = f.read().rsplit(")", 1)[1].split()
        with open(f"/proc/{pid}/status") as f:
            status = dict(line.split(":", 1) for line in f if ":" in line)
        kib = lambda key: int(status[key].split()[0]) * 1024
        return (int(fields[11]) + int(fields[12])) / TICKS, kib("VmRSS"), kib("RssAnon")
    except (OSError, KeyError, IndexError):
        return None


def stages(marks, samples, wall, cpu):
    out = []
    # The splitter indexes its input before it announces the first stage.
    if marks and marks[0][0] > 0:
        marks = [(0.0, "(before the first stage)")] + marks
    for i, (start, name) in enumerate(marks):
        end = marks[i + 1][0] if i + 1 < len(marks) else wall
        inside = [s for s in samples if start <= s[0] <= end]
        before = lambda t: max((s[1] for s in samples if s[0] <= t), default=0.0)
        out.append(
            {
                "name": name,
                "wall_seconds": round(end - start, 1),
                "cpu_seconds": round((cpu if i + 1 == len(marks) else before(end)) - before(start), 1),
                "peak_rss_bytes": max((s[2] for s in inside), default=0),
                "peak_disk_bytes": max((s[4] for s in inside), default=0),
            }
        )
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--name", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--disk", required=True)
    p.add_argument("command", nargs=argparse.REMAINDER)
    args = p.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    base = os.path.join(args.out, args.name)
    disk_before = disk_used(args.disk)
    samples = []
    with open(base + ".stdout", "wb") as out, open(base + ".stderr", "wb") as err:
        start = time.monotonic()
        child = subprocess.Popen(command, stdout=out, stderr=err)
        while True:
            pid, status, usage = os.wait4(child.pid, os.WNOHANG)
            now = time.monotonic() - start
            if pid:
                break
            seen = sample(child.pid)
            if seen:
                samples.append((round(now, 2), *seen, disk_used(args.disk)))
            # Short commands still get a sample or two.
            time.sleep(1 if now > 5 else 0.1)
    code = os.waitstatus_to_exitcode(status)
    cpu = usage.ru_utime + usage.ru_stime
    marks = [(float(t), name) for t, name in STAGE.findall(open(base + ".stderr", errors="replace").read())]
    result = {
        "name": args.name,
        "command": command,
        "exit_status": code,
        "cpu_model": cpu_model(),
        "wall_seconds": round(now, 1),
        "cpu_seconds": round(cpu, 1),
        "user_seconds": round(usage.ru_utime, 1),
        "system_seconds": round(usage.ru_stime, 1),
        "major_faults": usage.ru_majflt,
        "read_bytes": usage.ru_inblock * 512,
        "written_bytes": usage.ru_oublock * 512,
        "peak_rss_bytes": usage.ru_maxrss * 1024,
        "peak_anon_bytes": max((s[3] for s in samples), default=0),
        "disk_before_bytes": disk_before,
        "peak_disk_bytes": max((s[4] for s in samples), default=disk_before),
        "stages": stages(marks, samples, now, cpu),
        "sample_columns": ["seconds", "cpu_seconds", "rss_bytes", "anon_bytes", "disk_bytes"],
        "samples": samples,
    }
    with open(base + ".json", "w") as f:
        json.dump(result, f)
    gib = 1 << 30
    print(
        f"{args.name}: exit {code}, {now:.1f} s wall, {cpu:.1f} s CPU, "
        f"{result['peak_rss_bytes'] / gib:.2f} GiB peak RSS, "
        f"{result['peak_disk_bytes'] / gib:.1f} GiB peak disk ({disk_before / gib:.1f} before)",
        flush=True,
    )
    sys.exit(code if code >= 0 else 128 - code)


if __name__ == "__main__":
    main()
