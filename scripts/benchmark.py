"""Release subprocess measurements on a disposable, deterministic Rust corpus."""

import json
import math
import os
import resource
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def bench(binary, count):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "fixture"
        root.mkdir()
        env = dict(os.environ, ESPRIT_HOME=str(Path(tmp) / "home"))
        for i in range(count):
            path = root / f"group{i // 500}" / f"unit{i}.rs"
            path.parent.mkdir(exist_ok=True)
            path.write_text(f"pub fn task_{i:06}() {{}}\n", encoding="utf8")

        def timed(*args):
            start = time.perf_counter_ns()
            out = subprocess.run(
                [binary, "--offline", "--json", *args],
                capture_output=True,
                cwd=root,
                env=env,
                check=True,
                timeout=90,
            )
            return (time.perf_counter_ns() - start) / 1e6, json.loads(out.stdout)

        cold, _ = timed("version")
        initial, status = timed("index", ".")
        assert status["files"] == count
        unchanged, _ = timed("index", "--incremental")
        path.write_text("pub fn renamed() {}\n", encoding="utf8")
        update, _ = timed("index", "--incremental", "--file", str(path.relative_to(root)))
        assert timed("search", "renamed")[1][0]["path"] == path.relative_to(root).as_posix()
        samples = []
        for i in range(100):
            n = (i * 7919) % (count - 1)
            elapsed, hits = timed("search", f"task_{n:06}")
            assert hits[0]["path"] == f"group{n // 500}/unit{n}.rs"
            samples.append(elapsed)
        samples.sort()
        disk = sum(
            p.stat().st_size for p in Path(env["ESPRIT_HOME"]).rglob("*") if p.is_file()
        )
        print(
            json.dumps(
                {
                    "files": count,
                    "first_version_ms": cold,
                    "initial_ms": initial,
                    "unchanged_ms": unchanged,
                    "update_ms": update,
                    "state_bytes": disk,
                    "max_child_rss": resource.getrusage(
                        resource.RUSAGE_CHILDREN
                    ).ru_maxrss,
                    "search_ms": {
                        p: samples[math.ceil(p * len(samples) / 100) - 1]
                        for p in (50, 95, 99)
                    },
                }
            ),
            flush=True,
        )


if __name__ == "__main__":
    for size in sys.argv[2:]:
        bench(Path(sys.argv[1]).resolve(), int(size))
