# xlayer-devstack

A local, reusable end-to-end environment for X Layer, built on `op-devstack`.
It starts an in-process L1 plus N sequencers (an op-conductor cluster when
N > 1) and M RPC nodes on stable ports, deploys the chain once, and keeps all
state in a runtime directory so the environment can be stopped and started
again **without redeploying**.

It does not change production network behaviour. Downstream projects (for
example RCS) use this tool directly and need no local Optimism patches.

## Prerequisites

| Item | How to provide |
|------|----------------|
| op-reth binary | `just build-rust-release` (or any X Layer op-reth), then set `RUST_BINARY_PATH_OP_RETH` or `reth_binary` in the config |
| Forge artifacts | `forge build` in `packages/contracts-bedrock`, then set `OPTIMISM_ROOT` or `contracts_dir` in the config |
| `superchain-configs.zip` | `just build-superchain-go` (needed by the Go build) |

## Minimal example

```bash
export RUST_BINARY_PATH_OP_RETH=/abs/path/to/op-reth
export OPTIMISM_ROOT=/abs/path/to/optimism
RUNTIME=$(mktemp -d)

go run ./xlayer-devstack/cmd/xlayer-devstack start  --runtime-dir "$RUNTIME"   # clean dir: deploy + start
go run ./xlayer-devstack/cmd/xlayer-devstack status --runtime-dir "$RUNTIME"
cast block-number --rpc-url "$(jq -r .endpoints.l2_sequencer_rpc "$RUNTIME/endpoints.json")"

go run ./xlayer-devstack/cmd/xlayer-devstack stop   --runtime-dir "$RUNTIME"
go run ./xlayer-devstack/cmd/xlayer-devstack start  --runtime-dir "$RUNTIME"   # reuses state, no redeploy
```

Default ports come from `sysgo.DefaultXLayerRuntimePorts()` (L1 RPC 18545,
sequencer RPC 8080, RPC node 9295, ...). Override ports, node counts, RCS
filter URLs and prefunded accounts through `--config FILE` (JSON, see
`launcherConfig` in `cmd/xlayer-devstack/main.go`). `endpoints.json` in the
runtime directory lists every endpoint, process and data path.

## Persistent state

```text
<runtime>/config/   jwt.hex, l1-genesis.json, l2-genesis.json, rollup.json, launcher.json
<runtime>/state/    deployment.json, l1-system-configured
<runtime>/data/     l1/ and l2/<node>/ databases
<runtime>/logs/     manager.log
<runtime>/tmp/      ephemeral, recreated on every start
```

On restart the runtime validates the snapshot (hashes, chain IDs, ports,
markers) and reloads it. A partial or inconsistent directory fails fast instead
of being silently redeployed. Delete the whole runtime directory to start fresh.

## Tests

```bash
go test ./xlayer-devstack/...                                   # unit tests, no binaries needed
XLAYER_DEVSTACK_E2E=1 go test ./xlayer-devstack/cmd/xlayer-devstack -run TestRestartReusesDeployment -v
```

The second command starts from an empty directory, checks that the sequencer
produces blocks, stops and starts again, and asserts the deployment snapshot and
genesis hashes are unchanged and the chain continues from its previous height.
It needs the op-reth binary and Forge artifacts listed above.
