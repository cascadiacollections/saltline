#!/usr/bin/env python3
"""Count or sample the profiling build's threads on a device with simpleperf.

The profiling build's own timers (`just android-profile-run`) time one
thread's calls. NOTES §11 asks for more before a rendering change is kept:
what the whole GL thread did, counted by the CPU. This takes that
measurement, and the per-function profile that says where to look next:

* `stat` launches the installed profiling build and prints each busy
  thread's instructions and cycles over a window of the capture, per second
  and (with --fps) per frame. Instructions hardly vary run to run; cycles
  and time say what a change to memory traffic did. Compare builds over a
  few alternating runs each.
* `record` samples the same window with call stacks and prints, for one
  thread, the functions with the most time in themselves and (for names
  matching --want) in them and their callees.

The profiling APK is profileable from the shell, so no root is needed, but
simpleperf must attach with `--app`: by pid it is refused. Salt Line's own
library has no build id and is stripped of symbols in the APK, so its
frames come back as offsets; they are named here from the unstripped
library the APK was built from. Build it with symbols kept:

    CARGO_PROFILE_RELEASE_STRIP=none just android-profile-apk

and pass that library (the default path) with --lib. The offsets only fit
the library of the very build that is installed.

The window: the capture warms up for 2 s, then runs an 8 s phase with
texture updates. With the default --delay 3 --duration 7 the window lies
inside that phase on a phone that starts the app in about a second.

It never installs or unlocks: install with `just android-profile-run <apk>`
or adb first, and keep the device awake.
"""

import argparse
import bisect
import collections
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PACKAGE = "com.cascadiacollections.saltline.profile"
LIBRARY = "libsalt_line_godot.so"
EVENTS = ("instructions:u", "cpu-cycles:u")
STAT_ROW = re.compile(r"^\s*(.+?)\s+(\d+)\s+(\d+)\s+([\d,]+)\s+(\S+)\s+#")
SAMPLE_HEAD = re.compile(r"^(.+?)\t\s*\d+/(\d+)\s.*?:\s+(\d+)\s+\S+:\s*$")
FRAME = re.compile(r"^\s+[0-9a-f]+ (.*) \((.*)\)$")
OFFSET = re.compile(r"\[\+([0-9a-f]+)\]")


def stat_rows(text: str) -> dict[tuple[str, int], dict[str, int]]:
    """`simpleperf stat --per-thread` output as {(thread name, tid): {event: count}}."""
    rows: dict[tuple[str, int], dict[str, int]] = {}
    for line in text.splitlines():
        m = STAT_ROW.match(line)
        if m and m.group(5) in EVENTS:
            key = (m.group(1), int(m.group(3)))
            rows.setdefault(key, {})[m.group(5)] = int(m.group(4).replace(",", ""))
    return rows


def busiest(rows: dict[tuple[str, int], dict[str, int]], prefix: str) -> tuple[str, dict[str, int]] | None:
    """The thread whose name starts with `prefix` that ran the most instructions.

    Godot has two threads named `GLThread <n>`; the one that draws is the
    one that works."""
    named = [(key, counts) for key, counts in rows.items() if key[0].startswith(prefix)]
    if not named:
        return None
    key, counts = max(named, key=lambda row: row[1].get(EVENTS[0], 0))
    return key[0], counts


Sample = tuple[str, int, list[tuple[str, str]]]


def samples(text: str) -> list[Sample]:
    """`report_sample.py` output as (thread name, event count, frames leaf first).

    Each frame is (symbol, shared object)."""
    out: list[Sample] = []
    current: Sample | None = None
    for line in text.splitlines():
        if not line.strip():
            current = None
            continue
        head = SAMPLE_HEAD.match(line)
        if head:
            current = (head.group(1), int(head.group(3)), [])
            out.append(current)
            continue
        frame = FRAME.match(line)
        if frame and current is not None:
            current[2].append((frame.group(1), frame.group(2)))
    return out


class Symbols:
    """Function names by address, from `nm` of an unstripped library."""

    def __init__(self, nm_text: str):
        table = []
        for line in nm_text.splitlines():
            parts = line.split()
            if len(parts) == 3 and parts[1] in "tT" and not parts[2].startswith("$"):
                table.append((int(parts[0], 16), parts[2]))
        table.sort()
        self.addresses = [address for address, _ in table]
        self.names = [name for _, name in table]

    def name(self, offset: int) -> str | None:
        """The function holding `offset`: the last one starting at or before it."""
        i = bisect.bisect_right(self.addresses, offset) - 1
        return self.names[i] if i >= 0 else None


def frame_name(symbol: str, dso: str, symbols: Symbols | None) -> str:
    """A frame's function: named from `symbols` if it is an offset into our library."""
    if LIBRARY in dso and symbols is not None:
        m = OFFSET.search(symbol)
        if m:
            return symbols.name(int(m.group(1), 16)) or symbol
    return symbol.split("(")[0]


def profile(found: list[Sample], thread: str, symbols: Symbols | None) -> tuple[int, collections.Counter, collections.Counter]:
    """For the thread with the most samples whose name starts with `thread`:
    its total event count, and each function's count in itself and in
    itself and its callees."""
    by_thread = collections.Counter(name for name, _, _ in found if name.startswith(thread))
    if not by_thread:
        return 0, collections.Counter(), collections.Counter()
    chosen = by_thread.most_common(1)[0][0]
    total = 0
    alone: collections.Counter = collections.Counter()
    inclusive: collections.Counter = collections.Counter()
    for name, count, frames in found:
        if name != chosen or not frames:
            continue
        total += count
        names = [frame_name(symbol, dso, symbols) for symbol, dso in frames]
        alone[names[0]] += count
        for function in set(names):
            inclusive[function] += count
    return total, alone, inclusive


def tidy(name: str) -> str:
    """A demangled Rust name without its hash or the crate and trait noise."""
    name = re.sub(r"::h[0-9a-f]{16}$", "", name)
    name = re.sub(r"<(?:godot_core|salt_line_godot)::[^>]*? as ", "<", name)
    return name.replace("salt_line_godot::", "")


def demangle(names: list[str], filt: Path | None) -> dict[str, str]:
    if filt is None or not names:
        return {name: name for name in names}
    result = subprocess.run([str(filt)], input="\n".join(names), capture_output=True, text=True)
    return dict(zip(names, result.stdout.split("\n")))


class Device:
    def __init__(self, adb: str, serial: str | None):
        self.base = [adb] + (["-s", serial] if serial else [])

    def run(self, *args: str, timeout: float = 120) -> str:
        result = subprocess.run(self.base + list(args), capture_output=True, text=True, timeout=timeout)
        return result.stdout + result.stderr

    def shell(self, command: str, timeout: float = 120) -> str:
        return self.run("shell", command, timeout=timeout)

    def launch(self, package: str, delay: float) -> None:
        self.shell(f"am force-stop {package}")
        self.shell("input keyevent KEYCODE_WAKEUP")
        self.shell(f"monkey -p {package} -c android.intent.category.LAUNCHER 1")
        time.sleep(delay)


def main() -> int:
    sdk = Path(os.environ.get("ANDROID_HOME", Path.home() / "Android/Sdk"))
    ndks = sorted((sdk / "ndk").glob("*"), key=lambda p: tuple(int(n) for n in p.name.split(".") if n.isdigit()))
    root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("mode", choices=("stat", "record"))
    parser.add_argument("--serial", default=os.environ.get("ANDROID_SERIAL"))
    parser.add_argument("--package", default=PACKAGE, help="the installed build to run; it must be profileable")
    parser.add_argument("--adb", default=str(sdk / "platform-tools/adb"))
    parser.add_argument("--ndk", type=Path, default=os.environ.get("ANDROID_NDK_HOME") or (ndks[-1] if ndks else None))
    parser.add_argument("--delay", type=float, default=3, help="seconds from launch to the window")
    parser.add_argument("--duration", type=float, default=7, help="seconds counted or sampled")
    parser.add_argument("--thread", default="GLThread", help="thread name prefix")
    parser.add_argument("--fps", type=float, help="stat: also print counts per frame at this rate")
    parser.add_argument("--lib", type=Path, default=root / "target/aarch64-linux-android/release" / LIBRARY,
                        help="record: the unstripped library the installed APK was built from")
    parser.add_argument("--want", action="append", default=[], help="record: also list functions whose name contains this, with their callees")
    parser.add_argument("--top", type=int, default=25)
    parser.add_argument("--keep", type=Path, help="record: also write report_sample's text here")
    args = parser.parse_args()

    device = Device(args.adb, args.serial)
    device.run("wait-for-device")
    package = args.package
    if not device.shell(f"pm path {package}").strip().startswith("package:"):
        print(f"{package} is not installed", file=sys.stderr)
        return 2
    device.launch(package, args.delay)

    if args.mode == "stat":
        out = device.shell(
            f"simpleperf stat --app {package} --per-thread --duration {args.duration:g} -e {','.join(EVENTS)}",
            timeout=args.duration + 120,
        )
        device.shell(f"am force-stop {package}")
        found = busiest(stat_rows(out), args.thread)
        if found is None:
            print(out, file=sys.stderr)
            print(f"no thread named {args.thread}* was counted", file=sys.stderr)
            return 1
        name, counts = found
        for event in EVENTS:
            count = counts.get(event, 0)
            line = f"{name} {event}: {count / args.duration / 1e6:.1f}M/s"
            if args.fps:
                line += f", {count / args.duration / args.fps / 1e6:.3f}M/frame"
            print(line)
        return 0

    if args.ndk is None:
        print("no NDK found: pass --ndk", file=sys.stderr)
        return 2
    remote = "/data/local/tmp/saltline-perf.data"
    out = device.shell(
        f"simpleperf record --app {package} -e cpu-cycles:u -f 4000 --call-graph fp --duration {args.duration:g} -o {remote}",
        timeout=args.duration + 180,
    )
    device.shell(f"am force-stop {package}")
    with tempfile.TemporaryDirectory() as scratch:
        data = Path(scratch) / "perf.data"
        device.run("pull", remote, str(data))
        if not data.is_file():
            print(out, file=sys.stderr)
            return 1
        report = subprocess.run(
            [sys.executable, str(args.ndk / "simpleperf/report_sample.py"), "-i", str(data)],
            capture_output=True, text=True, cwd=scratch,
        ).stdout
    if args.keep:
        args.keep.write_text(report, encoding="utf-8")
    bin_dir = next(iter((args.ndk / "toolchains/llvm/prebuilt").glob("*/bin")), None)
    symbols = None
    if args.lib.is_file() and bin_dir:
        symbols = Symbols(subprocess.run([str(bin_dir / "llvm-nm"), str(args.lib)], capture_output=True, text=True).stdout)
        if not symbols.names:
            print(f"warning: {args.lib} has no symbols; build with CARGO_PROFILE_RELEASE_STRIP=none", file=sys.stderr)
    else:
        print(f"warning: no library at {args.lib}: Salt Line's frames stay offsets", file=sys.stderr)
    total, alone, inclusive = profile(samples(report), args.thread, symbols)
    if not total:
        print(f"no samples for a thread named {args.thread}*", file=sys.stderr)
        return 1
    names = demangle(list(set(alone) | set(inclusive)), bin_dir / "llvm-cxxfilt" if bin_dir else None)
    print(f"{args.thread}: {total / 1e6:.0f}M cycles sampled over {args.duration:g} s")
    print("-- in the function itself")
    for name, count in alone.most_common(args.top):
        print(f"{100 * count / total:5.1f}%  {tidy(names[name])[:100]}")
    if args.want:
        print("-- in the function and its callees")
        for name, count in inclusive.most_common():
            shown = tidy(names[name])
            if any(want in shown for want in args.want):
                print(f"{100 * count / total:5.1f}%  {shown[:100]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
