# Validate batcher queue reference release

This document describes the queue-reference cleanup portion of the branch. The additional catch-up loading and encoding-state changes are documented in batcher-memory-p0.md. Compression settings and transaction formats are preserved. The baseline production source is `ebaff34266fd161d3ea0c546b60b626e8cd9edb4`. The batcher, op-node, op-service, go.mod, and go.sum paths have no diff from the reused `op-stack:26f6e1e08b` source revision.

The observed heap profile attributed about 72.4% of the sampled increase to channel construction and encoding. The monitored channel queue peaked at 486 and later fell to four. This motivates the fix but does not establish that all four GiB of publishing allocations were retained by pruned channels. A/B results remain required.

## Run the GC regression on the test machine

Use the same test file against both production implementations:

- Baseline `70e065e652dc908cc8a8cfa444694d9d11afd8d2`: adds the GC test to otherwise unchanged production source.
- This branch: adds the reference cleanup.

From this branch's worktree:

```bash
bash ops/scripts/check-batcher-gc-ab.sh
```

The script creates an isolated baseline worktree under `.batcher-gc-ab`, prepares the pinned Go embed bundle, and runs baseline, fixed, and adjacent behavior checks. It never resets the invoking checkout. It needs the repository's Go toolchain and build tools. Go automatically selects `go1.26.4` from go.mod unless disabled in the environment. A missing embed bundle additionally needs jq, yq with TOML input support, zip, and the pinned superchain-registry submodule.

Expected evidence:

```text
baseline: expected result observed (exit=1)
fixed: expected result observed (exit=0)
behavior: expected result observed (exit=0)
```

The baseline must fail an executed `TestChannelManagerGC`, not merely fail compilation. The fixed GC check runs three times. Baseline failures may take about a minute because checks give finalizers ten seconds to run per scenario; the first package compilation can take longer.

The check invokes real manager cleanup methods, keeps the remaining manager alive, and observes finalizer callbacks on removed payloads. It validates partial/all channel pruning, partial/all block pruning, manager clear, and invalidated-channel removal. Retained queue payloads and existing resend/rewind/metric behavior are checked separately. It does not assert a particular backing-array layout or a machine-wide heap byte threshold.

Logs and exit codes are saved in `.batcher-gc-ab/`. A finalizer check is a focused reachability regression, not proof that this change alone fixes the original host OOM.

## Build matched batcher-only images

Only after the regression results are understood, build baseline and fixed binaries with the same toolchain and flags. Do not change op-node or reth images.

```bash
# Preserve the exact original stack image as the common runtime base.
docker image tag "$(docker inspect op-batcher --format '{{.Image}}')" op-stack:batcher-ab-runtime

# Run from the fix worktree. The regression script creates the baseline worktree.
FIX_ROOT=$(pwd)
BASE_ROOT="$FIX_ROOT/.batcher-gc-ab/baseline"

for variant in baseline fixed; do
  if [ "$variant" = baseline ]; then source_root="$BASE_ROOT"; else source_root="$FIX_ROOT"; fi
  mkdir -p "$source_root/.batcher-image"
  (
    cd "$source_root"
    CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -buildvcs=false -trimpath \
      -o .batcher-image/op-batcher ./op-batcher/cmd
  )
  printf 'FROM op-stack:batcher-ab-runtime\nCOPY op-batcher /app/op-batcher/bin/op-batcher\n' \
    > "$source_root/.batcher-image/Dockerfile"
  docker build -t "op-stack:batcher-ab-$variant" "$source_root/.batcher-image"
done
```

The example targets the x86-64 test machine. Host compilation and CGO settings are matched between the two variants. Their provenance differs from the previously built original image, so run a new baseline with these same settings instead of claiming it is byte-identical to the old binary.

## Compare fresh devnet runs

Use two fresh devnet initializations, the same account file and setup order, matched block gas/timing, 50% target utilization, equal transaction-count weights, seed, memory budgets, and collection settings. Redeploy benchmark contracts on each chain and use its actual deployment addresses. Save separate result directories.

Keep op-node and reth on their original images. Change only the op-batcher service image through an additional compose override after `docker-compose.batcher-profile.yml`:

```yaml
services:
  op-batcher:
    image: ${BATCHER_AB_IMAGE:?set the selected batcher image}
```

Select `op-stack:batcher-ab-baseline` for A and `op-stack:batcher-ab-fixed` for B. Leave the 16 GiB container limits and 12 GiB RSS guard unchanged. Save the batcher binary from each selected container into that run's output directory before profiling.

Use the toolkit supervisor's `--heap-force-gc` option in both runs. It forces GC at heap capture points and records an additional post-GC metrics event. This is an intentional diagnostic intervention and differs from the first non-forced-GC observation; apply it equally to A and B. Stop manually around 30–60 minutes if the resource guard has not already ended the run. Match comparison points by processed workload, elapsed time, safe/unsafe lag, and channel queue history, not RSS alone.

Compare post-GC heap profiles, in-use RLP/transaction allocations, heap trends, throughput, failures, and safe-head progress. Reduced post-GC heap with comparable work supports a contribution from obsolete references. Continued growth means further retention paths remain. Stable RSS is not required immediately after releasing references because Go may keep idle heap pages.

No local tests or node builds were executed. The test machine reproduced all six baseline GC failures and passed the fixed GC checks across three repetitions and adjacent behavior checks. Final count-only loading changes still require test-machine validation.
