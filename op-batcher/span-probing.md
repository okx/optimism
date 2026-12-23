# Measuring span channel compression

The batcher starts with the existing single-block path. Once an exact probe
shows at least fourfold compression, it can try a group in the same span.
The previous output size seeds the estimate. Later probes use compressed
growth per block, leaving roughly a fifth of the remaining space as headroom.
The publisher limits a group to 16 blocks and 12 MiB of encoded blocks.
A larger individual block follows the single-block path. No extra queue
holds payloads. A short group stays pending until enough blocks arrive,
loading pauses, a deadline is reached or publication is forced. This can
delay detection of an abrupt change by up to 15 more block arrivals.

The estimate only chooses when to encode. A grouped append writes the new
span once and checks both the RLP limit and the actual finished compressor
output. The span checkpoint shares immutable payloads, saves append-only
slice lengths and copies mutable bitsets. The existing double RLP buffer and
compressed-output cache retain the last verified prefix. On overshoot, replay
checks one prefix at a time in order. Only accepted blocks move the cursor.
An exact fit closes immediately. A first block may exceed the compressed
target but must obey the protocol RLP limit.

Compressed sizes can decrease. A fitting endpoint may span an intermediate
prefix that would have closed the old channel. The batcher accepts the
verified endpoint in this case. During replay it stops at the first full
prefix, without assuming any larger prefix would fail. Thus channel
boundaries can differ even when the decoded block sequence is identical.
Compression is serial and uses the configured algorithm and quality.

The span channel close log includes `compression_calls`,
`compression_input_bytes` (including rejections and replay),
`accepted_rlp_bytes` (final uncompressed RLP), `compression_elapsed`
and `compression_amplification` (cumulative input divided by accepted RLP).
Cache hits do not count as calls. These counters survive encoder discard
and clear on reset.

## Reproduce the comparison

From the repo root, prepare the pinned registry and Go bundle with
`just build-superchain-go`. The following Linux example builds the reference
from MR !92 by overlaying the original encoder and its original cache tests.
It keeps the fixture and counting compressor identical. It does not switch
branches. Use a quiet machine for timing and repeat to estimate variance.

```sh
python3 - <<'PY'
import json, os, pathlib, re, subprocess, tempfile
base = "e00bc4341dcbf2309684e914ba3f021595287271"
pkg = pathlib.Path("op-node/rollup/derive")
os.environ["GOMAXPROCS"] = "4"
with tempfile.TemporaryDirectory() as tmp:
    root = pathlib.Path(tmp)
    overlay = {}
    for name in ("span_channel_out.go", "span_channel_compression_test.go"):
        orig = subprocess.check_output(["git", "show", f"{base}:{pkg/name}"])
        (root/name).write_bytes(orig)
        overlay[str((pkg/name).resolve())] = str(root/name)
    for name in ("span_probe.go", "span_probe_test.go"):
        overlay[str((pkg/name).resolve())] = ""
    (root/"base.json").write_text(json.dumps({"Replace": overlay}))
    digests = {}
    for mode in ("Baseline", "Candidate"):
        extra = ["-overlay", str(root/"base.json")] if mode == "Baseline" else []
        exe = str(root/mode)
        subprocess.run(["go", "test", "-c", *extra, "-o", exe, "./"+str(pkg)], check=True)
        for case in ("reused", "diverse", "abrupt", "erc20", "mixed"):
            with (root/"log").open("w+") as log:
                cmd = [exe, "-test.run=^$", "-test.bench=^BenchmarkProbe"+mode+"$/^"+case+"$",
                       "-test.benchtime=1x", "-test.timeout=45m", "-test.v"]
                proc = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT)
                _, status, usage = os.wait4(proc.pid, 0)
                proc.returncode = os.waitstatus_to_exitcode(status)
                log.seek(0)
                output = log.read()
                print(output, "process CPU s", usage.ru_utime + usage.ru_stime,
                      "peak RSS KiB", usage.ru_maxrss, flush=True)
                if proc.returncode: raise SystemExit(proc.returncode)
                digest = re.search(r"wire=([0-9a-f]+)", output).group(1)
                if mode == "Candidate" and digests[case] != digest:
                    print("Packing differs for", case)
                digests[case] = digest
PY
```

Each operation packs 101 one-second blocks of 100 transactions through the
span encoder into six-blob-target Brotli-10 channels. The 16 deterministic
5,476-byte vectors are synthetic binary calldata with a shared selector.
Nonces, gas and signature fields vary. The other cases use independent
binary data, a switch to independent data at block index 50, ERC20 transfers,
and a mixture. The timed region begins with singular batches and ends with
framing and discard. It excludes RPC, deposit parsing and L1 publication.
Each frame maps to one blob. Compressed bytes omit frame headers.
The log gives exclusive block ends, frame counts per channel and a digest
of the complete fixed-ID frames. Both runs decode and check every transaction
and timestamp outside the timer. CPU and peak RSS cover the whole process,
including setup and verification. Live heap is sampled after GC with fixtures
and frames retained before decoding. Use `ns/op` for construction wall time.
