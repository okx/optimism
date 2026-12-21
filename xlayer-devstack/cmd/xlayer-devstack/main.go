package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"math/big"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/ethereum-optimism/optimism/op-chain-ops/devkeys"
	"github.com/ethereum-optimism/optimism/op-devstack/devtest"
	"github.com/ethereum-optimism/optimism/op-devstack/sysgo"
	"github.com/ethereum/go-ethereum/accounts/abi/bind"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/common/hexutil"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethclient"
	"github.com/ethereum/go-ethereum/log"
)

const manifestVersion = 2

type launcherConfig struct {
	ContractsDir                  string                   `json:"contracts_dir"`
	RethBinary                    string                   `json:"reth_binary"`
	SequencerCount                int                      `json:"sequencer_count,omitempty"`
	RPCCount                      int                      `json:"rpc_count,omitempty"`
	Ports                         sysgo.XLayerRuntimePorts `json:"ports"`
	PrefundedAccounts             []prefundedAccount       `json:"prefunded_accounts,omitempty"`
	RCSFilterEnabled              bool                     `json:"rcs_filter_enabled,omitempty"`
	RCSFilterURL                  string                   `json:"rcs_filter_url,omitempty"`
	RCSFilterURLs                 []string                 `json:"rcs_filter_urls,omitempty"`
	RCSFilterMaxEventBindings     int                      `json:"rcs_filter_max_event_bindings_per_tx,omitempty"`
	RCSFilterDenyReportMaxRecords int                      `json:"rcs_filter_deny_report_max_records,omitempty"`
}

type prefundedAccount struct {
	Address string `json:"address"`
	Balance string `json:"balance"`
	Code    string `json:"code,omitempty"`
}

type processIdentity struct {
	Name         string `json:"name"`
	PID          int    `json:"pid"`
	Executable   string `json:"executable"`
	StartTicks   string `json:"start_ticks,omitempty"`
	CommandMatch string `json:"command_match,omitempty"`
	Kind         string `json:"kind"`
}

type endpointsFile struct {
	Version          int                      `json:"version"`
	Status           string                   `json:"status"`
	RuntimeDir       string                   `json:"runtime_dir"`
	UpdatedAt        time.Time                `json:"updated_at"`
	Processes        []processIdentity        `json:"processes"`
	Ports            sysgo.XLayerRuntimePorts `json:"ports"`
	Endpoints        map[string]string        `json:"endpoints"`
	ChainIDs         map[string]string        `json:"chain_ids"`
	GenesisHashes    map[string]string        `json:"genesis_hashes"`
	RollupConfigHash string                   `json:"rollup_config_hash"`
	SystemContracts  map[string]string        `json:"system_contracts"`
	LogPaths         map[string]string        `json:"log_paths"`
	DataPaths        map[string]string        `json:"data_paths"`
	ConfigPath       string                   `json:"config_path"`
	DeploymentState  string                   `json:"deployment_state"`
	Topology         xlayerTopologyManifest   `json:"xlayer_topology"`
	LastError        string                   `json:"last_error,omitempty"`
}

type xlayerNodeManifest struct {
	Name               string `json:"name"`
	RPC                string `json:"rpc"`
	WS                 string `json:"ws"`
	AuthRPC            string `json:"auth_rpc"`
	P2P                string `json:"p2p"`
	CLRPC              string `json:"cl_rpc"`
	CLP2P              string `json:"cl_p2p"`
	Flashblocks        string `json:"flashblocks,omitempty"`
	ConductorRPC       string `json:"conductor_rpc,omitempty"`
	ConductorConsensus string `json:"conductor_consensus,omitempty"`
}

type xlayerTopologyManifest struct {
	SequencerCount int                  `json:"sequencer_count"`
	RPCCount       int                  `json:"rpc_count"`
	Sequencers     []xlayerNodeManifest `json:"sequencers"`
	RPCs           []xlayerNodeManifest `json:"rpcs"`
}

func main() {
	if len(os.Args) < 2 {
		usage()
		os.Exit(2)
	}
	command := os.Args[1]
	fs := flag.NewFlagSet(command, flag.ExitOnError)
	runtimeDir := fs.String("runtime-dir", os.Getenv("XLAYER_DEVSTACK_DIR"), "persistent runtime directory")
	configPath := fs.String("config", "", "launcher JSON configuration file")
	noFilter := fs.Bool("no-filter", false, "disable the RCS filter for this process start")
	filterMaxBindings := fs.Int("filter-max-event-bindings", 0, "override the RCS event matching limit for this process start")
	denyReportWindowMS := fs.Int("deny-report-window-ms", 0, "override the RCS deny report coalescing window for this process start")
	denyReportMaxRecords := fs.Int("deny-report-max-records", 0, "override the RCS deny report batch record limit for this process start")
	if err := fs.Parse(os.Args[2:]); err != nil {
		fatal(err)
	}
	if *runtimeDir == "" {
		fatal(errors.New("--runtime-dir or XLAYER_DEVSTACK_DIR is required"))
	}
	dir, err := filepath.Abs(*runtimeDir)
	if err != nil {
		fatal(err)
	}
	switch command {
	case "start":
		err = startCommand(dir, *configPath, *noFilter, *filterMaxBindings, *denyReportWindowMS, *denyReportMaxRecords)
	case "stop":
		err = stopCommand(dir)
	case "status":
		err = statusCommand(dir)
	case "serve":
		err = serveCommand(dir, *configPath, *noFilter, *filterMaxBindings, *denyReportWindowMS, *denyReportMaxRecords)
	default:
		usage()
		os.Exit(2)
	}
	if err != nil {
		fatal(err)
	}
}

func usage() {
	fmt.Fprintln(os.Stderr, "usage: xlayer-devstack {start|stop|status} --runtime-dir DIR [--config FILE]")
}

func fatal(err error) {
	fmt.Fprintln(os.Stderr, "xlayer-devstack:", err)
	os.Exit(1)
}

func startCommand(dir, configPath string, noFilter bool, filterMaxBindings, denyReportWindowMS, denyReportMaxRecords int) error {
	if filterMaxBindings < 0 || denyReportWindowMS < 0 || denyReportMaxRecords < 0 {
		return errors.New("per-start RCS filter limits cannot be negative")
	}
	if err := os.MkdirAll(filepath.Join(dir, "logs"), 0o755); err != nil {
		return err
	}
	if current, err := readEndpoints(dir); err == nil && current.Status == "running" {
		if processMatches(current.Processes, dir) {
			return fmt.Errorf("devstack is already running (manager PID %d)", managerPID(current.Processes))
		}
		return errors.New("state says running, but recorded process identity is gone or mismatched; inspect endpoints.json and logs before recovery")
	}
	if current, err := readEndpoints(dir); err == nil && current.Status == "starting" && processMatches(current.Processes, dir) {
		return fmt.Errorf("devstack is already starting (manager PID %d)", managerPID(current.Processes))
	}
	if err := resetEphemeralRuntime(dir); err != nil {
		return err
	}
	cfg, err := resolveConfig(dir, configPath)
	if err != nil {
		return err
	}
	if err := persistLauncherConfig(dir, cfg); err != nil {
		return err
	}
	if err := writeEndpoints(dir, endpointsFile{
		Version: manifestVersion, Status: "starting", RuntimeDir: dir, Ports: cfg.Ports,
		Endpoints: map[string]string{}, ChainIDs: map[string]string{}, GenesisHashes: map[string]string{},
		SystemContracts: map[string]string{}, LogPaths: map[string]string{"manager": filepath.Join(dir, "logs", "manager.log")},
		DataPaths: map[string]string{"runtime": dir}, ConfigPath: launcherConfigPath(dir), DeploymentState: "persistent-v1",
	}); err != nil {
		return err
	}
	bin, err := os.Executable()
	if err != nil {
		return err
	}
	logFile, err := os.OpenFile(filepath.Join(dir, "logs", "manager.log"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	args := []string{"serve", "--runtime-dir", dir, "--config", configPath}
	if noFilter {
		args = append(args, "--no-filter")
	}
	if filterMaxBindings > 0 {
		args = append(args, "--filter-max-event-bindings", strconv.Itoa(filterMaxBindings))
	}
	if denyReportWindowMS > 0 {
		args = append(args, "--deny-report-window-ms", strconv.Itoa(denyReportWindowMS))
	}
	if denyReportMaxRecords > 0 {
		args = append(args, "--deny-report-max-records", strconv.Itoa(denyReportMaxRecords))
	}
	cmd := exec.Command(bin, args...)
	// The launcher is a persistent runtime manager. Detach it from the short
	// `start` command's process group so the runtime survives its caller.
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	cmd.Stdout, cmd.Stderr = logFile, logFile
	if err := cmd.Start(); err != nil {
		logFile.Close()
		return err
	}
	_ = logFile.Close()

	deadline := time.Now().Add(5 * time.Minute)
	for time.Now().Before(deadline) {
		state, readErr := readEndpoints(dir)
		if readErr == nil {
			if state.Status == "running" {
				fmt.Printf("devstack running; endpoints/state: %s\n", endpointsPath(dir))
				return nil
			}
			if state.Status == "failed" {
				return fmt.Errorf("devstack startup failed: %s (see %s)", state.LastError, filepath.Join(dir, "logs", "manager.log"))
			}
		}
		if err := cmd.Process.Signal(syscall.Signal(0)); err != nil {
			return fmt.Errorf("devstack manager exited during startup; see %s", filepath.Join(dir, "logs", "manager.log"))
		}
		time.Sleep(500 * time.Millisecond)
	}
	return fmt.Errorf("timed out waiting for devstack readiness; manager PID %d may still be starting; see %s", cmd.Process.Pid, filepath.Join(dir, "logs", "manager.log"))
}

func resetEphemeralRuntime(dir string) error {
	tempDir := filepath.Join(dir, "tmp")
	if err := os.RemoveAll(tempDir); err != nil {
		return fmt.Errorf("clear ephemeral devstack runtime: %w", err)
	}
	if err := os.MkdirAll(tempDir, 0o755); err != nil {
		return fmt.Errorf("recreate ephemeral devstack runtime: %w", err)
	}
	return nil
}

func serveCommand(dir, configPath string, noFilter bool, filterMaxBindings, denyReportWindowMS, denyReportMaxRecords int) (err error) {
	if filterMaxBindings < 0 || denyReportWindowMS < 0 || denyReportMaxRecords < 0 {
		return errors.New("per-start RCS filter limits cannot be negative")
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	cfg, err := resolveConfig(dir, configPath)
	if err != nil {
		return err
	}
	if err := persistLauncherConfig(dir, cfg); err != nil {
		return err
	}
	runtimeCfg := cfg
	if noFilter {
		runtimeCfg.RCSFilterEnabled = false
	}
	if filterMaxBindings > 0 {
		runtimeCfg.RCSFilterMaxEventBindings = filterMaxBindings
	}
	if denyReportMaxRecords > 0 {
		runtimeCfg.RCSFilterDenyReportMaxRecords = denyReportMaxRecords
	}
	ctx, stopSignals := signalContext()
	logger := log.NewLogger(log.NewTerminalHandler(os.Stderr, true))
	t := devtest.NewRuntimeT(ctx, logger, dir)
	var runtime *sysgo.SingleChainRuntime
	defer func() {
		if p := recover(); p != nil {
			err = fmt.Errorf("runtime panic: %v", p)
			writeFailedState(dir, cfg, err)
		}
		if runtime != nil {
			t.Close()
		}
		if err != nil {
			writeFailedState(dir, cfg, err)
		}
	}()
	defer stopSignals()
	writeManagerState(dir, cfg, "starting", nil, "")
	ports := cfg.Ports
	genesisAlloc, err := l2AdditionalGenesisAlloc(cfg.PrefundedAccounts)
	if err != nil {
		return err
	}
	runtime = sysgo.NewXLayerRuntimeWithConfig(t, sysgo.PresetConfig{
		PersistentDir:              dir,
		L2AdditionalGenesisAlloc:   genesisAlloc,
		XLayerSequencerCount:       cfg.SequencerCount,
		XLayerRPCCount:             cfg.RPCCount,
		XLayerPorts:                &ports,
		LocalContractArtifactsPath: cfg.ContractsDir,
		OpRethOptions:              opRethOptions(runtimeCfg, denyReportWindowMS),
	})
	if err := waitForRPCs(ctx, cfg.Ports); err != nil {
		return err
	}
	if err := prefundAccounts(ctx, cfg); err != nil {
		return err
	}
	state, err := buildEndpoints(dir, cfg, runtime, os.Getpid())
	if err != nil {
		return err
	}
	state.Status = "running"
	if err := writeEndpoints(dir, state); err != nil {
		return err
	}
	<-ctx.Done()
	t.Close()
	runtime = nil
	state.Status = "stopped"
	state.UpdatedAt = time.Now().UTC()
	return writeEndpoints(dir, state)
}

func signalContext() (context.Context, func()) {
	ctx, cancel := context.WithCancel(context.Background())
	ch := make(chan os.Signal, 2)
	signal.Notify(ch, os.Interrupt, syscall.SIGTERM)
	go func() {
		select {
		case <-ch:
			cancel()
		case <-ctx.Done():
		}
	}()
	return ctx, func() { signal.Stop(ch); cancel() }
}

func resolveConfig(dir, configPath string) (launcherConfig, error) {
	cfg := launcherConfig{Ports: sysgo.DefaultXLayerRuntimePorts()}
	if configPath == "" {
		configPath = os.Getenv("XLAYER_DEVSTACK_CONFIG")
	}
	if configPath == "" {
		configPath = launcherConfigPath(dir)
	}
	if configPath != "" {
		data, err := os.ReadFile(configPath)
		if err == nil {
			if err := json.Unmarshal(data, &cfg); err != nil {
				return cfg, fmt.Errorf("decode launcher config: %w", err)
			}
		} else if !os.IsNotExist(err) || configPath != launcherConfigPath(dir) {
			return cfg, fmt.Errorf("read launcher config: %w", err)
		}
	}
	if reflect.DeepEqual(cfg.Ports, sysgo.XLayerRuntimePorts{}) {
		cfg.Ports = sysgo.DefaultXLayerRuntimePorts()
	}
	if cfg.SequencerCount == 0 {
		cfg.SequencerCount = len(cfg.Ports.Sequencers)
	}
	if cfg.RPCCount == 0 {
		cfg.RPCCount = len(cfg.Ports.RPCs)
	}
	if cfg.SequencerCount == 0 {
		cfg.SequencerCount = 1
	}
	if cfg.RPCCount == 0 {
		cfg.RPCCount = 1
	}
	if len(cfg.RCSFilterURLs) == 0 && cfg.RCSFilterURL != "" {
		cfg.RCSFilterURLs = make([]string, cfg.SequencerCount)
		for i := range cfg.RCSFilterURLs {
			cfg.RCSFilterURLs[i] = cfg.RCSFilterURL
		}
	}
	if len(cfg.RCSFilterURLs) == 0 {
		cfg.RCSFilterURLs = nil
	}
	if len(cfg.PrefundedAccounts) == 0 {
		cfg.PrefundedAccounts = nil
	}
	if cfg.ContractsDir == "" {
		if root := os.Getenv("OPTIMISM_ROOT"); root != "" {
			cfg.ContractsDir = filepath.Join(root, "packages", "contracts-bedrock", "forge-artifacts")
		} else if root := findOptimismRoot(dir); root != "" {
			cfg.ContractsDir = filepath.Join(root, "packages", "contracts-bedrock", "forge-artifacts")
		}
	}
	if cfg.RethBinary == "" {
		cfg.RethBinary = os.Getenv("RUST_BINARY_PATH_OP_RETH")
	}
	if cfg.RCSFilterEnabled && len(cfg.RCSFilterURLs) == 0 {
		return cfg, errors.New("rcs_filter_url or rcs_filter_urls is required when rcs_filter_enabled is true")
	}
	if len(cfg.RCSFilterURLs) > 0 && len(cfg.RCSFilterURLs) != cfg.SequencerCount {
		return cfg, fmt.Errorf("rcs_filter_urls must contain one URL per sequencer: got %d URLs for %d sequencers", len(cfg.RCSFilterURLs), cfg.SequencerCount)
	}
	if len(cfg.Ports.Sequencers) != cfg.SequencerCount || len(cfg.Ports.RPCs) != cfg.RPCCount {
		return cfg, fmt.Errorf("port topology does not match counts: %d/%d sequencers, %d/%d RPCs",
			len(cfg.Ports.Sequencers), cfg.SequencerCount, len(cfg.Ports.RPCs), cfg.RPCCount)
	}
	if cfg.RCSFilterMaxEventBindings < 0 || cfg.RCSFilterDenyReportMaxRecords < 0 {
		return cfg, errors.New("RCS filter limits cannot be negative")
	}
	for _, account := range cfg.PrefundedAccounts {
		if !common.IsHexAddress(account.Address) || account.Balance == "" {
			return cfg, fmt.Errorf("invalid prefunded account entry for address %q", account.Address)
		}
		balance, ok := new(big.Int).SetString(account.Balance, 10)
		if !ok || balance.Sign() < 0 {
			return cfg, fmt.Errorf("prefunded account balance must be decimal for %s", account.Address)
		}
		if account.Code != "" && !strings.HasPrefix(account.Code, "0x") {
			return cfg, fmt.Errorf("prefunded account code must be 0x-prefixed for %s", account.Address)
		}
		if account.Code != "" {
			if _, err := hex.DecodeString(strings.TrimPrefix(account.Code, "0x")); err != nil {
				return cfg, fmt.Errorf("prefunded account code is not valid hex for %s: %w", account.Address, err)
			}
		}
	}
	if cfg.ContractsDir == "" {
		return cfg, errors.New("contracts_dir must be set in --config or OPTIMISM_ROOT")
	}
	if cfg.RethBinary == "" {
		return cfg, errors.New("reth_binary must be set in --config or RUST_BINARY_PATH_OP_RETH")
	}
	var err error
	cfg.ContractsDir, err = filepath.Abs(cfg.ContractsDir)
	if err != nil {
		return cfg, err
	}
	cfg.RethBinary, err = filepath.Abs(cfg.RethBinary)
	if err != nil {
		return cfg, err
	}
	if st, err := os.Stat(cfg.ContractsDir); err != nil || !st.IsDir() {
		return cfg, fmt.Errorf("contracts_dir is not a readable directory: %s", cfg.ContractsDir)
	}
	if st, err := os.Stat(cfg.RethBinary); err != nil || st.IsDir() || st.Mode()&0o111 == 0 {
		return cfg, fmt.Errorf("reth_binary is not executable: %s", cfg.RethBinary)
	}
	if err := validatePorts(cfg.Ports); err != nil {
		return cfg, err
	}
	return cfg, nil
}

func findOptimismRoot(from string) string {
	for dir := from; ; dir = filepath.Dir(dir) {
		candidate := filepath.Join(dir, "deps", "optimism")
		if st, err := os.Stat(filepath.Join(candidate, "packages", "contracts-bedrock", "forge-artifacts")); err == nil && st.IsDir() {
			return candidate
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			return ""
		}
	}
}

func validatePorts(p sysgo.XLayerRuntimePorts) error {
	values := map[string]int{"l1_rpc": p.L1RPC, "l1_auth_rpc": p.L1AuthRPC, "l1_beacon": p.L1Beacon}
	seen := make(map[int]string)
	add := func(name string, port int) {
		values[name] = port
	}
	for index, node := range p.Sequencers {
		prefix := fmt.Sprintf("sequencer%d", index+1)
		add(prefix+"_rpc", node.RPC)
		add(prefix+"_ws", node.WS)
		add(prefix+"_auth_rpc", node.AuthRPC)
		add(prefix+"_p2p", node.P2P)
		add(prefix+"_cl_rpc", node.CLRPC)
		add(prefix+"_cl_p2p", node.CLP2P)
		if node.Flashblocks > 0 {
			add(prefix+"_flashblocks", node.Flashblocks)
		}
	}
	for index, node := range p.RPCs {
		prefix := fmt.Sprintf("rpc%d", index+1)
		add(prefix+"_rpc", node.RPC)
		add(prefix+"_ws", node.WS)
		add(prefix+"_auth_rpc", node.AuthRPC)
		add(prefix+"_p2p", node.P2P)
		add(prefix+"_cl_rpc", node.CLRPC)
		add(prefix+"_cl_p2p", node.CLP2P)
	}
	for name, port := range values {
		if port < 1 || port > 65535 {
			return fmt.Errorf("port %s must be between 1 and 65535, got %d", name, port)
		}
		if other, ok := seen[port]; ok {
			return fmt.Errorf("port %d is assigned to both %s and %s", port, other, name)
		}
		seen[port] = name
	}
	return nil
}

func persistLauncherConfig(dir string, cfg launcherConfig) error {
	path := launcherConfigPath(dir)
	data, err := json.MarshalIndent(cfg, "", "  ")
	if err != nil {
		return err
	}
	if existing, err := os.ReadFile(path); err == nil {
		var old launcherConfig
		if err := json.Unmarshal(existing, &old); err != nil {
			return fmt.Errorf("persisted launcher config is invalid: %w", err)
		}
		if !reflect.DeepEqual(old, cfg) {
			return errors.New("launcher config differs from persisted config; refusing to reuse incompatible runtime state")
		}
		return nil
	} else if !os.IsNotExist(err) {
		return err
	}
	return writeAtomic(path, data, 0o600)
}

func opRethOptions(cfg launcherConfig, denyReportWindowMS int) []sysgo.OpRethOption {
	options := []sysgo.OpRethOption{sysgo.OpRethWithBinaryPath(cfg.RethBinary)}
	for _, item := range []struct {
		env  string
		flag string
	}{
		{"XLAYER_DEVSTACK_TXPOOL_MAX_ACCOUNT_SLOTS", "--txpool.max-account-slots"},
		{"XLAYER_DEVSTACK_TXPOOL_PENDING_MAX_COUNT", "--txpool.pending-max-count"},
		{"XLAYER_DEVSTACK_TXPOOL_PENDING_MAX_SIZE", "--txpool.pending-max-size"},
		{"XLAYER_DEVSTACK_TXPOOL_BASEFEE_MAX_COUNT", "--txpool.basefee-max-count"},
		{"XLAYER_DEVSTACK_TXPOOL_BASEFEE_MAX_SIZE", "--txpool.basefee-max-size"},
		{"XLAYER_DEVSTACK_TXPOOL_QUEUED_MAX_COUNT", "--txpool.queued-max-count"},
		{"XLAYER_DEVSTACK_TXPOOL_QUEUED_MAX_SIZE", "--txpool.queued-max-size"},
	} {
		if value := os.Getenv(item.env); value != "" {
			options = append(options, sysgo.OpRethWithExtraArgs(item.flag+"="+value))
		}
	}
	if cfg.RCSFilterEnabled && len(cfg.RCSFilterURLs) > 0 {
		options = append(options, sysgo.OpRethWithXLayerRCSFilterOptions(
			cfg.RCSFilterURLs,
			cfg.RCSFilterMaxEventBindings,
			denyReportWindowMS,
			cfg.RCSFilterDenyReportMaxRecords,
		))
	}
	return options
}

func buildEndpoints(dir string, cfg launcherConfig, rt *sysgo.SingleChainRuntime, managerPID int) (endpointsFile, error) {
	ports := cfg.Ports
	depl := rt.L2Network.XLayerSystemContractAddresses()
	l1Hash := rt.L1Network.Genesis().ToBlock().Hash().Hex()
	l2Hash := rt.L2Network.Genesis().ToBlock().Hash().Hex()
	rollupBytes, err := json.Marshal(rt.L2Network.RollupConfig())
	if err != nil {
		return endpointsFile{}, err
	}
	rollupHash := sha256.Sum256(rollupBytes)
	manager, err := currentProcessIdentity("manager", "manager")
	if err != nil {
		return endpointsFile{}, err
	}
	manager.PID = managerPID
	processes := []processIdentity{manager,
		{Name: "l1-execution-beacon-op-node-batcher-proposer", PID: managerPID, Executable: manager.Executable, StartTicks: manager.StartTicks, Kind: "in-process"},
	}
	endpoints := map[string]string{
		"l1_rpc": portURL("http", ports.L1RPC), "l1_auth_rpc": portURL("http", ports.L1AuthRPC), "l1_beacon": portURL("http", ports.L1Beacon),
	}
	logPaths := map[string]string{"manager": filepath.Join(dir, "logs", "manager.log")}
	dataPaths := map[string]string{
		"l1": filepath.Join(dir, "data", "l1"), "jwt": filepath.Join(dir, "config", "jwt.hex"),
		"deployment_state": filepath.Join(dir, "state", "deployment.json"),
		"l1_genesis":       filepath.Join(dir, "config", "l1-genesis.json"),
		"l2_genesis":       filepath.Join(dir, "config", "l2-genesis.json"),
		"rollup":           filepath.Join(dir, "config", "rollup.json"),
	}
	topology := xlayerTopologyManifest{
		SequencerCount: cfg.SequencerCount,
		RPCCount:       cfg.RPCCount,
		Sequencers:     make([]xlayerNodeManifest, 0, cfg.SequencerCount),
		RPCs:           make([]xlayerNodeManifest, 0, cfg.RPCCount),
	}

	addNode := func(name string, nodePorts sysgo.XLayerNodePorts, conductor *sysgo.Conductor) (xlayerNodeManifest, error) {
		node := rt.Nodes[name]
		if node == nil {
			return xlayerNodeManifest{}, fmt.Errorf("missing XLayer node %q", name)
		}
		el, ok := node.EL.(*sysgo.OpReth)
		if !ok {
			return xlayerNodeManifest{}, fmt.Errorf("%s EL is %T; expected op-reth", name, node.EL)
		}
		identity, err := processIdentityForPID("l2-"+name+"-el", el.PID(), cfg.RethBinary, "child")
		if err != nil {
			return xlayerNodeManifest{}, err
		}
		processes = append(processes, identity)
		manifest := xlayerNodeManifest{
			Name: name, RPC: portURL("http", nodePorts.RPC), WS: portURL("ws", nodePorts.WS),
			AuthRPC: portURL("http", nodePorts.AuthRPC), P2P: portURL("tcp", nodePorts.P2P),
			CLRPC: portURL("http", nodePorts.CLRPC), CLP2P: portURL("tcp", nodePorts.CLP2P),
		}
		if nodePorts.Flashblocks > 0 {
			manifest.Flashblocks = portURL("ws", nodePorts.Flashblocks)
		}
		if conductor != nil {
			manifest.ConductorRPC = conductor.HTTPEndpoint()
			manifest.ConductorConsensus = conductor.ConsensusEndpoint()
		}
		endpoints[name+"_rpc"] = manifest.RPC
		endpoints[name+"_ws"] = manifest.WS
		endpoints[name+"_auth_rpc"] = manifest.AuthRPC
		endpoints[name+"_p2p"] = manifest.P2P
		endpoints[name+"_cl_rpc"] = manifest.CLRPC
		endpoints[name+"_cl_p2p"] = manifest.CLP2P
		if manifest.Flashblocks != "" {
			endpoints[name+"_flashblocks"] = manifest.Flashblocks
		}
		logPaths[name] = filepath.Join(dir, "tmp", "l2-el-"+name+"-195", "logs")
		dataPaths[name] = filepath.Join(dir, "data", "l2", name)
		return manifest, nil
	}

	for index, nodePorts := range ports.Sequencers {
		name := sysgo.XLayerSequencerName(index + 1)
		manifest, err := addNode(name, nodePorts, rt.Conductors[name])
		if err != nil {
			return endpointsFile{}, err
		}
		topology.Sequencers = append(topology.Sequencers, manifest)
	}
	for index, nodePorts := range ports.RPCs {
		name := sysgo.XLayerRPCName(index + 1)
		manifest, err := addNode(name, nodePorts, nil)
		if err != nil {
			return endpointsFile{}, err
		}
		topology.RPCs = append(topology.RPCs, manifest)
	}
	if len(topology.Sequencers) > 0 {
		endpoints["l2_sequencer_rpc"] = topology.Sequencers[0].RPC
		endpoints["l2_sequencer_ws"] = topology.Sequencers[0].WS
		endpoints["l2_sequencer_auth_rpc"] = topology.Sequencers[0].AuthRPC
		endpoints["l2_sequencer_p2p"] = topology.Sequencers[0].P2P
		endpoints["l2_sequencer_cl_rpc"] = topology.Sequencers[0].CLRPC
		endpoints["l2_sequencer_cl_p2p"] = topology.Sequencers[0].CLP2P
		endpoints["flashblocks"] = topology.Sequencers[0].Flashblocks
	}
	if len(topology.RPCs) > 0 {
		endpoints["l2_validator_rpc"] = topology.RPCs[0].RPC
		endpoints["l2_validator_ws"] = topology.RPCs[0].WS
		endpoints["l2_validator_auth_rpc"] = topology.RPCs[0].AuthRPC
		endpoints["l2_validator_p2p"] = topology.RPCs[0].P2P
		endpoints["l2_validator_cl_rpc"] = topology.RPCs[0].CLRPC
		endpoints["l2_validator_cl_p2p"] = topology.RPCs[0].CLP2P
	}

	return endpointsFile{
		Version: manifestVersion, Status: "starting", RuntimeDir: dir, UpdatedAt: time.Now().UTC(),
		Processes: processes, Ports: ports, Endpoints: endpoints, Topology: topology,
		ChainIDs:      map[string]string{"l1": rt.L1Network.ChainID().String(), "l2": rt.L2Network.ChainID().String()},
		GenesisHashes: map[string]string{"l1": l1Hash, "l2": l2Hash}, RollupConfigHash: "0x" + hex.EncodeToString(rollupHash[:]),
		SystemContracts: map[string]string{
			"system_config": depl["system_config"].Hex(), "dispute_game_factory": depl["dispute_game_factory"].Hex(),
			"l1_standard_bridge": depl["l1_standard_bridge"].Hex(), "proxy_admin": depl["proxy_admin"].Hex(),
			"permissionless_delayed_weth": depl["permissionless_delayed_weth"].Hex(),
		},
		LogPaths: logPaths, DataPaths: dataPaths,
		ConfigPath: launcherConfigPath(dir), DeploymentState: "persistent-v1",
	}, nil
}

func waitForRPCs(ctx context.Context, ports sysgo.XLayerRuntimePorts) error {
	deadline := time.NewTimer(3 * time.Minute)
	defer deadline.Stop()
	ticker := time.NewTicker(time.Second)
	defer ticker.Stop()
	for {
		ready := rpcReady(ctx, portURL("http", ports.L1RPC), nil)
		for _, node := range ports.Sequencers {
			ready = ready && rpcReady(ctx, portURL("http", node.RPC), big.NewInt(195))
		}
		for _, node := range ports.RPCs {
			ready = ready && rpcReady(ctx, portURL("http", node.RPC), big.NewInt(195))
		}
		if ready {
			return nil
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-deadline.C:
			return errors.New("timed out waiting for L1 and L2 JSON-RPC endpoints")
		case <-ticker.C:
		}
	}
}

func prefundAccounts(ctx context.Context, cfg launcherConfig) error {
	if len(cfg.PrefundedAccounts) == 0 {
		return nil
	}
	if len(cfg.Ports.Sequencers) == 0 {
		return errors.New("prefunding requires at least one XLayer sequencer")
	}
	endpoint := portURL("http", cfg.Ports.Sequencers[0].RPC)
	client, err := ethclient.DialContext(ctx, endpoint)
	if err != nil {
		return fmt.Errorf("connect to XLayer RPC to fund configured accounts: %w", err)
	}
	defer client.Close()
	keys, err := devkeys.NewMnemonicDevKeys(devkeys.TestMnemonic)
	if err != nil {
		return fmt.Errorf("load devstack funding key: %w", err)
	}
	funderKey, err := keys.Secret(devkeys.UserKey(10_000))
	if err != nil {
		return fmt.Errorf("derive devstack funding key: %w", err)
	}
	funder := crypto.PubkeyToAddress(funderKey.PublicKey)
	chainID, err := client.ChainID(ctx)
	if err != nil {
		return fmt.Errorf("read XLayer chain ID for account funding: %w", err)
	}
	signer := types.LatestSignerForChainID(chainID)
	for _, account := range cfg.PrefundedAccounts {
		address := common.HexToAddress(account.Address)
		wanted, ok := new(big.Int).SetString(account.Balance, 10)
		if !ok || wanted.Sign() < 0 {
			return fmt.Errorf("invalid prefunded balance for %s", account.Address)
		}
		if account.Code != "" {
			currentCode, err := client.CodeAt(ctx, address, nil)
			if err != nil {
				return fmt.Errorf("read code for prefunded account %s: %w", account.Address, err)
			}
			if !configuredCodeMatches(currentCode, account.Code) {
				return fmt.Errorf("configured code differs from L2 genesis for prefunded account %s", account.Address)
			}
		}
		current, err := client.BalanceAt(ctx, address, nil)
		if err != nil {
			return fmt.Errorf("read balance for prefunded account %s: %w", account.Address, err)
		}
		if current.Cmp(wanted) >= 0 {
			continue
		}
		nonce, err := client.PendingNonceAt(ctx, funder)
		if err != nil {
			return fmt.Errorf("read devstack funder nonce: %w", err)
		}
		gasPrice, err := client.SuggestGasPrice(ctx)
		if err != nil {
			return fmt.Errorf("read gas price for prefunding: %w", err)
		}
		tx := types.NewTx(&types.LegacyTx{
			Nonce: nonce, To: &address, Value: new(big.Int).Sub(wanted, current), Gas: 21_000, GasPrice: gasPrice,
		})
		tx, err = types.SignTx(tx, signer, funderKey)
		if err != nil {
			return fmt.Errorf("sign funding transaction for %s: %w", account.Address, err)
		}
		if err := client.SendTransaction(ctx, tx); err != nil {
			return fmt.Errorf("send funding transaction for %s: %w", account.Address, err)
		}
		if _, err := bind.WaitMined(ctx, client, tx); err != nil {
			return fmt.Errorf("wait for funding transaction for %s: %w", account.Address, err)
		}
	}
	return nil
}

func l2AdditionalGenesisAlloc(accounts []prefundedAccount) (types.GenesisAlloc, error) {
	alloc := make(types.GenesisAlloc)
	for _, account := range accounts {
		if account.Code == "" {
			continue
		}
		address := common.HexToAddress(account.Address)
		if address == (common.Address{}) {
			return nil, errors.New("additional L2 genesis code account has a zero address")
		}
		if _, exists := alloc[address]; exists {
			return nil, fmt.Errorf("duplicate additional L2 genesis code account %s", account.Address)
		}
		code := common.FromHex(account.Code)
		if len(code) == 0 {
			return nil, fmt.Errorf("additional L2 genesis code is empty for %s", account.Address)
		}
		balance, ok := new(big.Int).SetString(account.Balance, 10)
		if !ok || balance.Sign() < 0 {
			return nil, fmt.Errorf("invalid additional L2 genesis balance for %s", account.Address)
		}
		alloc[address] = types.Account{Code: code, Balance: balance}
	}
	return alloc, nil
}
func configuredCodeMatches(current []byte, configured string) bool {
	want, err := hexutil.Decode(configured)
	return err == nil && bytes.Equal(current, want)
}

func rpcReady(ctx context.Context, endpoint string, expected *big.Int) bool {
	client, err := ethclient.DialContext(ctx, endpoint)
	if err != nil {
		return false
	}
	defer client.Close()
	chainID, err := client.ChainID(ctx)
	if err != nil {
		return false
	}
	if expected != nil && chainID.Cmp(expected) != 0 {
		return false
	}
	_, err = client.BlockNumber(ctx)
	return err == nil
}

func statusCommand(dir string) error {
	state, err := readEndpoints(dir)
	if err != nil {
		return fmt.Errorf("no launcher state at %s: %w", endpointsPath(dir), err)
	}
	if state.Status == "running" && processMatches(state.Processes, dir) {
		data, _ := json.MarshalIndent(state, "", "  ")
		fmt.Println(string(data))
		return nil
	}
	fmt.Printf("status: stopped or stale (%s)\n", endpointsPath(dir))
	return nil
}

func stopCommand(dir string) error {
	state, err := readEndpoints(dir)
	if err != nil {
		return fmt.Errorf("no launcher state at %s: %w", endpointsPath(dir), err)
	}
	if state.Status == "stopped" {
		fmt.Println("devstack stopped")
		return nil
	}
	manager := managerIdentity(state.Processes)
	if manager.PID == 0 {
		if state.Status == "stopped" {
			return nil
		}
		return errors.New("endpoints file has no manager process identity")
	}
	if !identityMatches(manager, dir) {
		return fmt.Errorf("refusing to signal PID %d: recorded process identity does not match this runtime", manager.PID)
	}
	proc, err := os.FindProcess(manager.PID)
	if err != nil {
		return err
	}
	if err := proc.Signal(os.Interrupt); err != nil {
		return fmt.Errorf("send graceful interrupt to manager PID %d: %w", manager.PID, err)
	}
	deadline := time.Now().Add(90 * time.Second)
	for time.Now().Before(deadline) {
		if state, err := readEndpoints(dir); err == nil && state.Status == "stopped" {
			fmt.Println("devstack stopped")
			return nil
		}
		if !identityMatches(manager, dir) {
			fmt.Println("devstack stopped")
			return nil
		}
		time.Sleep(500 * time.Millisecond)
	}
	if !identityMatches(manager, dir) {
		return errors.New("manager identity changed during shutdown; refusing forced kill")
	}
	if err := proc.Signal(syscall.SIGKILL); err != nil {
		return fmt.Errorf("graceful stop timed out and forced kill failed: %w", err)
	}
	return errors.New("graceful stop timed out; manager was force-killed after identity revalidation")
}

func currentProcessIdentity(name, kind string) (processIdentity, error) {
	exe, err := os.Executable()
	if err != nil {
		return processIdentity{}, err
	}
	return processIdentityForPID(name, os.Getpid(), exe, kind)
}

func processIdentityForPID(name string, pid int, executable, kind string) (processIdentity, error) {
	ticks, err := processStartTicks(pid)
	if err != nil {
		return processIdentity{}, fmt.Errorf("read start time for %s PID %d: %w", name, pid, err)
	}
	args, err := os.ReadFile(fmt.Sprintf("/proc/%d/cmdline", pid))
	if err != nil {
		return processIdentity{}, fmt.Errorf("read command line for %s PID %d: %w", name, pid, err)
	}
	return processIdentity{Name: name, PID: pid, Executable: executable, StartTicks: ticks, CommandMatch: strings.ReplaceAll(string(args), "\x00", " "), Kind: kind}, nil
}

func processMatches(processes []processIdentity, dir string) bool {
	return identityMatches(managerIdentity(processes), dir)
}

func identityMatches(identity processIdentity, dir string) bool {
	if identity.PID < 2 || identity.StartTicks == "" {
		return false
	}
	ticks, err := processStartTicks(identity.PID)
	if err != nil || ticks != identity.StartTicks {
		return false
	}
	cmdline, err := os.ReadFile(fmt.Sprintf("/proc/%d/cmdline", identity.PID))
	if err != nil {
		return false
	}
	cmd := strings.ReplaceAll(string(cmdline), "\x00", " ")
	return strings.Contains(cmd, " serve ") && strings.Contains(cmd, dir)
}

func processStartTicks(pid int) (string, error) {
	data, err := os.ReadFile(fmt.Sprintf("/proc/%d/stat", pid))
	if err != nil {
		return "", err
	}
	end := strings.LastIndexByte(string(data), ')')
	if end < 0 {
		return "", errors.New("invalid proc stat")
	}
	fields := strings.Fields(string(data[end+1:]))
	if len(fields) <= 19 {
		return "", errors.New("short proc stat")
	}
	return fields[19], nil
}

func managerPID(processes []processIdentity) int { return managerIdentity(processes).PID }

func managerIdentity(processes []processIdentity) processIdentity {
	for _, process := range processes {
		if process.Name == "manager" {
			return process
		}
	}
	return processIdentity{}
}

func writeManagerState(dir string, cfg launcherConfig, status string, rt *sysgo.SingleChainRuntime, lastError string) {
	state := endpointsFile{Version: manifestVersion, Status: status, RuntimeDir: dir, UpdatedAt: time.Now().UTC(), Ports: cfg.Ports,
		Endpoints: map[string]string{}, ChainIDs: map[string]string{}, GenesisHashes: map[string]string{}, SystemContracts: map[string]string{},
		LogPaths:   map[string]string{"manager": filepath.Join(dir, "logs", "manager.log")},
		DataPaths:  map[string]string{"runtime": dir, "jwt": filepath.Join(dir, "config", "jwt.hex")},
		ConfigPath: launcherConfigPath(dir), DeploymentState: "persistent-v1", LastError: lastError}
	if id, err := currentProcessIdentity("manager", "manager"); err == nil {
		state.Processes = []processIdentity{id}
	}
	if rt != nil {
		if full, err := buildEndpoints(dir, cfg, rt, os.Getpid()); err == nil {
			state = full
			state.Status = status
			state.LastError = lastError
		}
	}
	_ = writeEndpoints(dir, state)
}

func writeFailedState(dir string, cfg launcherConfig, err error) {
	writeManagerState(dir, cfg, "failed", nil, err.Error())
}

func writeEndpoints(dir string, state endpointsFile) error {
	state.UpdatedAt = time.Now().UTC()
	data, err := json.MarshalIndent(state, "", "  ")
	if err != nil {
		return err
	}
	return writeAtomic(endpointsPath(dir), data, 0o644)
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

func readEndpoints(dir string) (endpointsFile, error) {
	data, err := os.ReadFile(endpointsPath(dir))
	if err != nil {
		return endpointsFile{}, err
	}
	var out endpointsFile
	err = json.Unmarshal(data, &out)
	if err == nil && out.Version != manifestVersion {
		err = fmt.Errorf("unsupported endpoints schema version %d", out.Version)
	}
	return out, err
}

func waitHTTP(ctx context.Context, endpoint string) bool {
	req, _ := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		return false
	}
	io.Copy(io.Discard, resp.Body)
	resp.Body.Close()
	return resp.StatusCode < 500
}

func portURL(scheme string, port int) string { return fmt.Sprintf("%s://127.0.0.1:%d", scheme, port) }
func endpointsPath(dir string) string        { return filepath.Join(dir, "endpoints.json") }
func launcherConfigPath(dir string) string   { return filepath.Join(dir, "config", "launcher.json") }
