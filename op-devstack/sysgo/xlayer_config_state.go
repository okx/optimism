package sysgo

import (
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"path/filepath"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"

	"github.com/ethereum-optimism/optimism/op-devstack/devtest"
)

// XLayerConfigState is the stable L2 address used by the execution client to
// load feature and precompile flags. It matches XLAYER_CONFIG_STATE in
// rust/op-revm/src/xlayer_config.rs.
var XLayerConfigState = common.HexToAddress("0x786c617965720000000000000000000000000102")

var XLayerConfigStateAuthorizedL1Slot = crypto.Keccak256Hash([]byte("xlayer.config.state.authorized.l1"))

// xlayerConfigStateArtifact is the Forge artifact installed at XLayerConfigState.
const xlayerConfigStateArtifact = "XLayerConfigState.sol/XLayerConfigState.json"

func readXLayerConfigStateRuntime(artifactsDir string) ([]byte, error) {
	if artifactsDir == "" {
		return nil, fmt.Errorf("x-layer config state: local contract artifacts dir is required")
	}
	path := filepath.Join(artifactsDir, xlayerConfigStateArtifact)
	raw, err := os.ReadFile(path)
	if err != nil {
		return nil, fmt.Errorf("x-layer config state: read artifact %s: %w", path, err)
	}
	var artifact struct {
		DeployedBytecode struct {
			Object string `json:"object"`
		} `json:"deployedBytecode"`
	}
	if err := json.Unmarshal(raw, &artifact); err != nil {
		return nil, fmt.Errorf("x-layer config state: parse artifact %s: %w", path, err)
	}
	runtime := common.FromHex(artifact.DeployedBytecode.Object)
	if len(runtime) == 0 {
		return nil, fmt.Errorf("x-layer config state: empty runtime bytecode in artifact %s", path)
	}
	return runtime, nil
}

// injectXLayerConfigState installs XLayerConfigState at its stable L2 address
// and seeds the one-time authorization slot for the L1 XLayerSystemConfig
// address. The caller must finalize the genesis hash after all predeploys.
func injectXLayerConfigState(
	t devtest.T,
	l2 *L2Network,
	artifactsDir string,
	authorizedL1SystemConfig common.Address,
) {
	if l2 == nil || l2.genesis == nil {
		return
	}
	if l2.genesis.Alloc == nil {
		l2.genesis.Alloc = make(types.GenesisAlloc)
	}

	runtime, err := readXLayerConfigStateRuntime(artifactsDir)
	t.Require().NoError(err, "read x-layer config state runtime bytecode")
	l2.genesis.Alloc[XLayerConfigState] = types.Account{
		Code:    runtime,
		Balance: big.NewInt(0),
		Nonce:   1,
		Storage: map[common.Hash]common.Hash{
			XLayerConfigStateAuthorizedL1Slot: common.BytesToHash(authorizedL1SystemConfig.Bytes()),
		},
	}
}
