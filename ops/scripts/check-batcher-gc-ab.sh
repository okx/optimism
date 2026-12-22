#!/usr/bin/env bash
# Run on the test machine. The baseline includes the same GC test but no production fix.
set -euo pipefail

repo_root=$(git rev-parse --show-toplevel)
baseline_commit=70e065e652dc908cc8a8cfa444694d9d11afd8d2
output_dir="$repo_root/.batcher-gc-ab"
baseline_dir="$output_dir/baseline"
mkdir -p "$output_dir"

for program in go git python3 sha256sum; do
  command -v "$program" >/dev/null || { echo "Missing command: $program" >&2; exit 1; }
done

if [[ ! -d "$baseline_dir" ]]; then
  git -C "$repo_root" worktree add --detach "$baseline_dir" "$baseline_commit"
fi
if [[ "$(git -C "$baseline_dir" rev-parse HEAD)" != "$baseline_commit" ]]; then
  echo "Existing baseline worktree has a different commit; refusing to reset it." >&2
  exit 1
fi
if [[ -n "$(git -C "$baseline_dir" status --porcelain --untracked-files=no)" ]]; then
  echo "Baseline worktree has tracked changes; refusing to use it." >&2
  exit 1
fi

bundle_rel=op-core/superchain/superchain-configs.zip
expected_sha=$(awk '{print $1}' "$repo_root/$bundle_rel.sha256")
if [[ ! -f "$repo_root/$bundle_rel" ]] || [[ "$(sha256sum "$repo_root/$bundle_rel" | awk '{print $1}')" != "$expected_sha" ]]; then
  # This is the repository's normal embed-bundle prerequisite, not a test result.
  for program in jq yq zip; do
    command -v "$program" >/dev/null || { echo "Bundle generation needs $program; install the repository build tools, then rerun." >&2; exit 1; }
  done
  git -C "$repo_root" submodule update --init --depth 1 -- superchain-registry
  (cd "$repo_root" && bash op-core/superchain/sync-superchain.sh)
fi
if [[ "$(awk '{print $1}' "$baseline_dir/$bundle_rel.sha256")" != "$expected_sha" ]]; then
  echo "Baseline and fix embed-bundle pins differ." >&2
  exit 1
fi
cp "$repo_root/$bundle_rel" "$baseline_dir/$bundle_rel"

run_case() {
  local name=$1 directory=$2 expression=$3 repeats=$4
  echo "Running $name (first compilation may take several minutes)..."
  local rc=0
  (cd "$directory" && GOMAXPROCS="${GOMAXPROCS:-4}" go test -p 2 -timeout 5m \
    -json -count "$repeats" ./op-batcher/batcher -run "$expression") \
    > "$output_dir/$name.jsonl" 2>&1 || rc=$?
  printf '%s\n' "$rc" > "$output_dir/$name.exit"
}

run_case baseline "$baseline_dir" '^TestChannelManagerGC$' 1
run_case fixed "$repo_root" '^TestChannelManagerGC$' 3
run_case behavior "$repo_root" '^(TestChannelManagerBatchType|TestChannelManager_PruneBlocks|TestChannelManager_PruneChannels|TestChannelManager_handleChannelInvalidated)$' 1

python3 - "$output_dir" <<'PY'
import json
from pathlib import Path
import sys

out = Path(sys.argv[1])
passed = True
for name in ('baseline', 'fixed', 'behavior'):
    rows = []
    for line in (out / (name + '.jsonl')).read_text().splitlines():
        try:
            rows.append(json.loads(line))
        except ValueError:
            pass
    code = int((out / (name + '.exit')).read_text())
    gc_failed = any(r.get('Test') == 'TestChannelManagerGC' and r.get('Action') == 'fail' for r in rows)
    gc_passes = sum(r.get('Test') == 'TestChannelManagerGC' and r.get('Action') == 'pass' for r in rows)
    retention_failed = any('removed payloads remain reachable' in r.get('Output', '') for r in rows)
    panicked = any('panic:' in r.get('Output', '') for r in rows)
    tests_ran = any(r.get('Action') == 'run' and r.get('Test') for r in rows)
    if name == 'baseline':
        ok = code != 0 and gc_failed and retention_failed and not panicked
    elif name == 'fixed':
        ok = code == 0 and gc_passes == 3
    else:
        expected = {'TestChannelManagerBatchType', 'TestChannelManager_PruneBlocks', 'TestChannelManager_PruneChannels', 'TestChannelManager_handleChannelInvalidated'}
        completed = {r.get('Test') for r in rows if r.get('Action') == 'pass'}
        ok = code == 0 and tests_ran and expected <= completed
    passed = passed and ok
    print('{}: {} (exit={})'.format(name, 'expected result observed' if ok else 'NOT VERIFIED', code))
    for r in rows:
        if r.get('Action') in ('fail', 'pass') and r.get('Test', '').startswith('TestChannelManagerGC/'):
            print('  {} {}'.format(r['Action'], r['Test']))
    if not ok:
        print('\n'.join((out / (name + '.jsonl')).read_text().splitlines()[-35:]))
print('Evidence directory: {}'.format(out))
# A compile, toolchain, or dependency failure must never be mistaken for a reproduced GC failure.
sys.exit(0 if passed else 1)
PY
