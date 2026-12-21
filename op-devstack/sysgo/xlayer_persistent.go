package sysgo

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/common/hexutil"
	"github.com/ethereum/go-ethereum/core"

	"github.com/ethereum-optimism/optimism/op-chain-ops/devkeys"
	"github.com/ethereum-optimism/optimism/op-devstack/devtest"
	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-service/eth"
)

const xlayerPersistentStateVersion = 2

// XLayerNodePorts describes the stable public listener ports for one XLayer
// execution/client pair.
type XLayerNodePorts struct {
	RPC         int `json:"rpc"`
	WS          int `json:"ws"`
	AuthRPC     int `json:"auth_rpc"`
	P2P         int `json:"p2p"`
	CLRPC       int `json:"cl_rpc"`
	CLP2P       int `json:"cl_p2p"`
	Flashblocks int `json:"flashblocks,omitempty"`
}

// XLayerRuntimePorts describes the stable public listener ports for a standalone
// XLayer devstack. Private service ports may still be allocated dynamically.
type XLayerRuntimePorts struct {
	L1RPC      int               `json:"l1_rpc"`
	L1AuthRPC  int               `json:"l1_auth_rpc"`
	L1Beacon   int               `json:"l1_beacon"`
	Sequencers []XLayerNodePorts `json:"sequencers"`
	RPCs       []XLayerNodePorts `json:"rpcs"`
}

// DefaultXLayerRuntimePorts returns the conventional local development ports.
func DefaultXLayerRuntimePorts() XLayerRuntimePorts {
	return XLayerRuntimePorts{
		L1RPC: 18545, L1AuthRPC: 18551, L1Beacon: 18553,
		Sequencers: []XLayerNodePorts{{
			RPC: 8080, WS: 8081, AuthRPC: 9195, P2P: 10000,
			CLRPC: 9545, CLP2P: 10002, Flashblocks: 9094,
		}},
		RPCs: []XLayerNodePorts{{
			RPC: 9295, WS: 9296, AuthRPC: 9297, P2P: 10001,
			CLRPC: 9546, CLP2P: 10003,
		}},
	}
}

// OpRethWithXLayerRuntimePorts maps the sequencer and validator ELs to their
// stable local RPC, Engine API, and P2P ports. The sequencer also publishes
// flashblocks on the configured port.
func XLayerSequencerName(index int) string {
	if index == 1 {
		return XLayerSequencerNodeName
	}
	return fmt.Sprintf("%s%d", XLayerSequencerNodeName, index)
}

// XLayerRPCName returns the stable component name for a 1-based RPC index.
func XLayerRPCName(index int) string {
	return fmt.Sprintf("rpc%d", index)
}

// XLayerSequencerIndex parses a sequencer component name.
func XLayerSequencerIndex(name string) (int, bool) {
	return xlayerNodeIndex(name, XLayerSequencerNodeName)
}

// XLayerRPCIndex parses an RPC component name.
func XLayerRPCIndex(name string) (int, bool) {
	return xlayerNodeIndex(name, "rpc")
}

func xlayerNodeIndex(name, prefix string) (int, bool) {
	if name == prefix {
		return 1, true
	}
	suffix := strings.TrimPrefix(name, prefix)
	if suffix == name || suffix == "" {
		return 0, false
	}
	index, err := strconv.Atoi(suffix)
	return index, err == nil && index > 0
}

// OpRethWithXLayerRuntimePorts maps XLayer execution nodes to their stable
// local RPC, Engine API, P2P, and Flashblocks ports.
func OpRethWithXLayerRuntimePorts(ports XLayerRuntimePorts) OpRethOption {
	return OpRethOptionFn(func(_ devtest.T, target ComponentTarget, cfg *OpRethConfig) {
		var nodePorts XLayerNodePorts
		if index, ok := XLayerSequencerIndex(target.Name); ok && index <= len(ports.Sequencers) {
			nodePorts = ports.Sequencers[index-1]
		} else if index, ok := XLayerRPCIndex(target.Name); ok && index <= len(ports.RPCs) {
			nodePorts = ports.RPCs[index-1]
		} else {
			return
		}
		cfg.PinnedPorts = true
		cfg.HTTPPort, cfg.WSPort, cfg.AuthPort, cfg.P2PPort = nodePorts.RPC, nodePorts.WS, nodePorts.AuthRPC, nodePorts.P2P
		if nodePorts.Flashblocks > 0 {
			cfg.FlashblocksPort = nodePorts.Flashblocks
		}
	})
}

// L2CLWithXLayerRuntimePorts assigns stable op-node RPC and P2P ports.
func L2CLWithXLayerRuntimePorts(ports XLayerRuntimePorts) L2CLOption {
	return L2CLOptionFn(func(_ devtest.T, target ComponentTarget, cfg *L2CLConfig) {
		var nodePorts XLayerNodePorts
		if index, ok := XLayerSequencerIndex(target.Name); ok && index <= len(ports.Sequencers) {
			nodePorts = ports.Sequencers[index-1]
		} else if index, ok := XLayerRPCIndex(target.Name); ok && index <= len(ports.RPCs) {
			nodePorts = ports.RPCs[index-1]
		} else {
			return
		}
		cfg.RPCListenPort, cfg.P2PListenPort = nodePorts.CLRPC, nodePorts.CLP2P
	})
}

// OpRethWithXLayerRCSFilterOptions binds each sequencer to exactly one RCS
// endpoint. Validators never receive the RCS filter.
func OpRethWithXLayerRCSFilterOptions(urls []string, maxEventBindings, denyReportWindowMS, denyReportMaxRecords int) OpRethOption {
	return OpRethOptionFn(func(_ devtest.T, target ComponentTarget, cfg *OpRethConfig) {
		index, ok := XLayerSequencerIndex(target.Name)
		if !ok || index > len(urls) || urls[index-1] == "" {
			return
		}
		args := []string{"--rcs-filter.enabled", "--rcs-filter.rcs-base-url=" + urls[index-1]}
		if maxEventBindings > 0 {
			args = append(args, fmt.Sprintf("--rcs-filter.max-event-bindings-per-tx=%d", maxEventBindings))
		}
		if denyReportWindowMS > 0 {
			args = append(args, fmt.Sprintf("--rcs-filter.deny-report-window-ms=%d", denyReportWindowMS))
		}
		if denyReportMaxRecords > 0 {
			args = append(args, fmt.Sprintf("--rcs-filter.deny-report-max-records=%d", denyReportMaxRecords))
		}
		cfg.ExtraArgs = append(cfg.ExtraArgs, args...)
	})
}

type xlayerPersistentDeployment struct {
	Version        int                 `json:"version"`
	Ports          *XLayerRuntimePorts `json:"ports,omitempty"`
	L1Genesis      *core.Genesis       `json:"l1_genesis"`
	L2Genesis      *core.Genesis       `json:"l2_genesis"`
	Rollup         *rollup.Config      `json:"rollup_config"`
	L1ChainID      uint64              `json:"l1_chain_id"`
	L2ChainID      uint64              `json:"l2_chain_id"`
	SystemConfig   common.Address      `json:"system_config"`
	DisputeFactory common.Address      `json:"dispute_game_factory"`
	L1Bridge       common.Address      `json:"l1_standard_bridge"`
	ProxyAdmin     common.Address      `json:"proxy_admin"`
	DelayedWETH    common.Address      `json:"permissionless_delayed_weth"`
	OPCMImpl       common.Address      `json:"opcm_impl"`
	MIPSImpl       common.Address      `json:"mips_impl"`
	L1GenesisHash  common.Hash         `json:"l1_genesis_hash"`
	L2GenesisHash  common.Hash         `json:"l2_genesis_hash"`
	RollupHash     common.Hash         `json:"rollup_config_hash"`
}

func (s *xlayerPersistentDeployment) toWorld(keys devkeys.Keys) singleChainRuntimeWorld {
	return singleChainRuntimeWorld{
		L1Network: &L1Network{name: "l1", chainID: eth.ChainIDFromUInt64(s.L1ChainID), genesis: s.L1Genesis, blockTime: XLayerDefaultL1BlockTime},
		L2Network: &L2Network{
			name: "l2a", chainID: eth.ChainIDFromUInt64(s.L2ChainID), l1ChainID: eth.ChainIDFromUInt64(s.L1ChainID),
			genesis: s.L2Genesis, rollupCfg: s.Rollup,
			deployment: &L2Deployment{systemConfigProxyAddr: s.SystemConfig, disputeGameFactoryProxy: s.DisputeFactory,
				l1StandardBridgeProxy: s.L1Bridge, proxyAdmin: s.ProxyAdmin, permissionlessDelayedWETHProxy: s.DelayedWETH},
			opcmImpl: s.OPCMImpl, mipsImpl: s.MIPSImpl, keys: keys,
		},
	}
}

func xlayerPersistentStatePath(dir string) string {
	return filepath.Join(dir, "state", "deployment.json")
}

func writePersistentJWTSecret(t devtest.T, dir string) (string, [32]byte) {
	path := filepath.Join(dir, "config", "jwt.hex")
	if _, err := os.Stat(path); err == nil {
		return path, readJWTSecret(t, path)
	} else if !os.IsNotExist(err) {
		t.Require().NoError(err, "inspect persistent JWT secret")
	}
	if _, err := os.Stat(xlayerPersistentStatePath(dir)); err == nil {
		panic("persistent XLayer state is partial: deployment snapshot exists but JWT secret is missing")
	}
	var secret [32]byte
	secret[0] = 123
	t.Require().NoError(os.MkdirAll(filepath.Dir(path), 0o700), "create persistent config directory")
	t.Require().NoError(os.WriteFile(path, []byte(hexutil.Encode(secret[:])), 0o600), "write persistent JWT secret")
	return path, secret
}

func loadXLayerPersistentWorld(t devtest.T, cfg PresetConfig, keys devkeys.Keys) (singleChainRuntimeWorld, bool) {
	if cfg.PersistentDir == "" {
		return singleChainRuntimeWorld{}, false
	}
	path := xlayerPersistentStatePath(cfg.PersistentDir)
	data, err := os.ReadFile(path)
	if os.IsNotExist(err) {
		t.Require().False(cfg.PersistentStateLoaded, "persistent XLayer state is partial: deployment snapshot is missing")
		return singleChainRuntimeWorld{}, false
	}
	readyMarker := filepath.Join(cfg.PersistentDir, "state", "l1-system-configured")
	if _, err := os.Stat(readyMarker); err != nil {
		panic(fmt.Errorf("persistent XLayer state is partial: L1 SystemConfig initialization marker is missing: %s", readyMarker))
	}
	t.Require().NoError(err, "read persistent XLayer deployment snapshot")
	var state xlayerPersistentDeployment
	t.Require().NoError(json.Unmarshal(data, &state), "decode persistent XLayer deployment snapshot")
	t.Require().Equal(xlayerPersistentStateVersion, state.Version, "persistent XLayer state version is incompatible")
	t.Require().NotNil(state.L1Genesis, "persistent XLayer state has no L1 genesis")
	t.Require().NotNil(state.L2Genesis, "persistent XLayer state has no L2 genesis")
	t.Require().NotNil(state.Rollup, "persistent XLayer state has no rollup config")
	t.Require().NotNil(state.L1Genesis.Config, "persistent L1 genesis has no chain config")
	t.Require().NotNil(state.L2Genesis.Config, "persistent L2 genesis has no chain config")
	t.Require().NotNil(state.L1Genesis.Config.ChainID, "persistent L1 genesis has no chain ID")
	t.Require().NotNil(state.L2Genesis.Config.ChainID, "persistent L2 genesis has no chain ID")
	t.Require().NotNil(state.Rollup.L2ChainID, "persistent rollup config has no L2 chain ID")
	t.Require().Equal(uint64(900), state.L1ChainID, "persistent XLayer L1 chain ID is incompatible")
	t.Require().Equal(XLayerDefaultL2ChainID, state.L2ChainID, "persistent XLayer L2 chain ID is incompatible")
	t.Require().Equal(state.L1ChainID, state.L1Genesis.Config.ChainID.Uint64(), "persistent L1 genesis chain ID is inconsistent")
	t.Require().Equal(state.L2ChainID, state.L2Genesis.Config.ChainID.Uint64(), "persistent L2 genesis chain ID is inconsistent")
	t.Require().Equal(state.L2ChainID, state.Rollup.L2ChainID.Uint64(), "persistent rollup chain ID is inconsistent")
	for name, address := range map[string]common.Address{
		"SystemConfig": state.SystemConfig, "DisputeGameFactory": state.DisputeFactory,
		"L1StandardBridge": state.L1Bridge, "ProxyAdmin": state.ProxyAdmin,
		"PermissionlessDelayedWETH": state.DelayedWETH, "OPCM implementation": state.OPCMImpl,
		"MIPS implementation": state.MIPSImpl,
	} {
		t.Require().NotEqual(common.Address{}, address, "persistent XLayer %s address is missing", name)
	}
	if cfg.XLayerPorts != nil {
		t.Require().NotNil(state.Ports, "persistent XLayer state has no port configuration")
		t.Require().Equal(*cfg.XLayerPorts, *state.Ports, "persistent XLayer ports are incompatible with requested ports")
	}
	validatePersistentHash(t, "L1 genesis", state.L1GenesisHash, state.L1Genesis.ToBlock().Hash())
	validatePersistentHash(t, "L2 genesis", state.L2GenesisHash, state.L2Genesis.ToBlock().Hash())
	validatePersistentHash(t, "rollup config", state.RollupHash, hashJSON(t, state.Rollup))
	validatePersistentJSON(t, filepath.Join(cfg.PersistentDir, "config", "l1-genesis.json"), state.L1Genesis)
	validatePersistentJSON(t, filepath.Join(cfg.PersistentDir, "config", "l2-genesis.json"), state.L2Genesis)
	validatePersistentJSON(t, filepath.Join(cfg.PersistentDir, "config", "rollup.json"), state.Rollup)
	readJWTSecret(t, filepath.Join(cfg.PersistentDir, "config", "jwt.hex"))
	return state.toWorld(keys), true
}

func validatePersistentJSON(t devtest.T, path string, expected any) {
	data, err := os.ReadFile(path)
	t.Require().NoError(err, "persistent config file is missing: %s", path)
	actual := reflect.New(reflect.TypeOf(expected))
	t.Require().NoError(json.Unmarshal(data, actual.Interface()), "decode persistent config file %s", path)
	actualJSON, err := json.Marshal(actual.Elem().Interface())
	t.Require().NoError(err, "canonicalize persistent config file %s", path)
	expectedJSON, err := json.Marshal(expected)
	t.Require().NoError(err, "canonicalize expected config for %s", path)
	t.Require().Equal(string(expectedJSON), string(actualJSON), "persistent config file does not match deployment snapshot: %s", path)
}

func markXLayerSystemConfigReady(t devtest.T, dir string) {
	if dir == "" {
		return
	}
	path := filepath.Join(dir, "state", "l1-system-configured")
	t.Require().NoError(writeAtomic(path, []byte("xlayer-persistent-v1\n"), 0o600), "record L1 SystemConfig initialization")
}

func persistXLayerWorld(t devtest.T, dir string, world singleChainRuntimeWorld, ports *XLayerRuntimePorts) {
	if dir == "" {
		return
	}
	state := xlayerPersistentDeployment{
		Version:   xlayerPersistentStateVersion,
		Ports:     ports,
		L1Genesis: world.L1Network.genesis, L2Genesis: world.L2Network.genesis,
		Rollup:    world.L2Network.rollupCfg,
		L1ChainID: world.L1Network.chainID.ToBig().Uint64(), L2ChainID: world.L2Network.chainID.ToBig().Uint64(),
		SystemConfig:   world.L2Network.deployment.systemConfigProxyAddr,
		DisputeFactory: world.L2Network.deployment.disputeGameFactoryProxy,
		L1Bridge:       world.L2Network.deployment.l1StandardBridgeProxy,
		ProxyAdmin:     world.L2Network.deployment.proxyAdmin,
		DelayedWETH:    world.L2Network.deployment.permissionlessDelayedWETHProxy,
		OPCMImpl:       world.L2Network.opcmImpl, MIPSImpl: world.L2Network.mipsImpl,
		L1GenesisHash: world.L1Network.genesis.ToBlock().Hash(),
		L2GenesisHash: world.L2Network.genesis.ToBlock().Hash(),
		RollupHash:    hashJSON(t, world.L2Network.rollupCfg),
	}
	data, err := json.MarshalIndent(state, "", "  ")
	t.Require().NoError(err, "marshal persistent XLayer deployment snapshot")
	path := xlayerPersistentStatePath(dir)
	t.Require().NoError(os.MkdirAll(filepath.Dir(path), 0o755), "create persistent XLayer state directory")
	t.Require().NoError(writeAtomic(path, data, 0o644), "write persistent XLayer deployment snapshot")

	for name, value := range map[string]any{"l1-genesis.json": state.L1Genesis, "l2-genesis.json": state.L2Genesis, "rollup.json": state.Rollup} {
		encoded, err := json.MarshalIndent(value, "", "  ")
		t.Require().NoError(err, "marshal %s", name)
		t.Require().NoError(writeAtomic(filepath.Join(dir, "config", name), encoded, 0o644), "write %s", name)
	}
}

func writeAtomic(path string, data []byte, mode os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, data, mode); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

func hashJSON(t devtest.T, value any) common.Hash {
	data, err := json.Marshal(value)
	t.Require().NoError(err, "marshal config for state hash")
	return common.BytesToHash(sha256Sum(data))
}

func sha256Sum(data []byte) []byte {
	h := sha256.Sum256(data)
	return h[:]
}

func validatePersistentHash(t devtest.T, name string, saved, actual common.Hash) {
	t.Require().Equal(saved, actual, fmt.Sprintf("persisted %s hash does not match its contents", name))
}
