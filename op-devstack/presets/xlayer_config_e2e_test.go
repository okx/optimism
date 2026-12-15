package presets_test

import (
	"context"
	"crypto/ecdsa"
	"math/big"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/ethereum/go-ethereum"
	"github.com/ethereum/go-ethereum/accounts/abi/bind"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethclient"
	"github.com/holiman/uint256"

	"github.com/ethereum-optimism/optimism/op-chain-ops/devkeys"
	"github.com/ethereum-optimism/optimism/op-chain-ops/foundry"
	"github.com/ethereum-optimism/optimism/op-devstack/devtest"
	"github.com/ethereum-optimism/optimism/op-devstack/presets"
	"github.com/ethereum-optimism/optimism/op-devstack/sysgo"
	"github.com/ethereum-optimism/optimism/op-e2e/e2eutils/intentbuilder"
	"github.com/ethereum-optimism/optimism/op-service/bigs"
	"github.com/ethereum-optimism/optimism/op-service/eth"
)

const (
	configTestOwnerKey devkeys.UserKey = 10_001
	configTestTimeout                  = 2 * time.Minute
	configTestGasLimit                 = 2_000_000
	gaslessAllowance   uint64          = 16_777_216
	// configTestEffectiveMargin leaves room for the L1 deposit to be derived on L2 before the
	// config's effective block; L2 rejects a config whose effective block is not in the future.
	configTestEffectiveMargin uint64 = 30
)

var (
	configTestProbe         = []byte{0xde, 0xad, 0xbe, 0xef}
	configTestGaslessTarget = common.HexToAddress("0x1000000000000000000000000000000000000001")
	configTestMLDSAAddress  = common.HexToAddress("0x786c617965720000000000000000000000000100")
	configTestSLHDSAAddress = common.HexToAddress("0x786c617965720000000000000000000000000101")
)

func configTestSelector(sig string) []byte {
	return crypto.Keccak256([]byte(sig))[:4]
}

func packAddressCall(sig string, addr common.Address) []byte {
	data := configTestSelector(sig)
	return append(data, common.LeftPadBytes(addr.Bytes(), 32)...)
}

func packBoolCall(sig string, enabled bool) []byte {
	data := configTestSelector(sig)
	value := byte(0)
	if enabled {
		value = 1
	}
	return append(data, common.LeftPadBytes([]byte{value}, 32)...)
}

func packGaslessTargetCall(target common.Address, enabled bool, gasLimit uint64) []byte {
	data := configTestSelector("setFullyGaslessTarget(address,bool,uint64)")
	data = append(data, common.LeftPadBytes(target.Bytes(), 32)...)
	value := byte(0)
	if enabled {
		value = 1
	}
	data = append(data, common.LeftPadBytes([]byte{value}, 32)...)
	return append(data, common.LeftPadBytes(new(big.Int).SetUint64(gasLimit).Bytes(), 32)...)
}

func waitMined(
	t devtest.T,
	client *ethclient.Client,
	tx *types.Transaction,
) *types.Receipt {
	receipt, err := bind.WaitMined(t.Ctx(), client, tx)
	t.Require().NoError(err, "wait for transaction")
	t.Require().Equal(types.ReceiptStatusSuccessful, receipt.Status, "transaction reverted")
	return receipt
}

func sendL2Call(
	t devtest.T,
	client *ethclient.Client,
	key *ecdsa.PrivateKey,
	to common.Address,
	data []byte,
) {
	sendCall(t, client, key, to, data)
}

func sendL1Call(
	t devtest.T,
	client *ethclient.Client,
	key *ecdsa.PrivateKey,
	to common.Address,
	data []byte,
) {
	sendCall(t, client, key, to, data)
}

func sendCall(
	t devtest.T,
	client *ethclient.Client,
	key *ecdsa.PrivateKey,
	to common.Address,
	data []byte,
) {
	chainID, err := client.ChainID(t.Ctx())
	t.Require().NoError(err, "read L2 chain ID")
	nonce, err := client.PendingNonceAt(t.Ctx(), crypto.PubkeyToAddress(key.PublicKey))
	t.Require().NoError(err, "read L2 transaction nonce")
	tx := types.NewTx(&types.LegacyTx{
		Nonce:    nonce,
		GasPrice: big.NewInt(1_000_000_000),
		Gas:      configTestGasLimit,
		To:       &to,
		Data:     data,
	})
	signed, err := types.SignTx(tx, types.LatestSignerForChainID(chainID), key)
	t.Require().NoError(err, "sign L2 call")
	t.Require().NoError(client.SendTransaction(t.Ctx(), signed), "send L2 call")
	waitMined(t, client, signed)
}

func submitGaslessTx(
	t devtest.T,
	client *ethclient.Client,
	key *ecdsa.PrivateKey,
) (*types.Transaction, error) {
	chainID, err := client.ChainID(t.Ctx())
	if err != nil {
		return nil, err
	}
	nonce, err := client.PendingNonceAt(t.Ctx(), crypto.PubkeyToAddress(key.PublicKey))
	if err != nil {
		return nil, err
	}
	tx := types.NewTx(&types.DynamicFeeTx{
		ChainID:   chainID,
		Nonce:     nonce,
		GasTipCap: big.NewInt(0),
		GasFeeCap: big.NewInt(0),
		Gas:       50_000,
		To:        &configTestGaslessTarget,
		Data:      configTestProbe,
	})
	signed, err := types.SignTx(tx, types.LatestSignerForChainID(chainID), key)
	if err != nil {
		return nil, err
	}
	if err := client.SendTransaction(t.Ctx(), signed); err != nil {
		return nil, err
	}
	return signed, nil
}

// l1ToL2Alias mirrors AddressAliasHelper.applyL1ToL2Alias.
func l1ToL2Alias(l1 common.Address) common.Address {
	offset := new(big.Int).SetBytes(common.FromHex("0x1111000000000000000000000000000000001111"))
	sum := new(big.Int).Add(new(big.Int).SetBytes(l1.Bytes()), offset)
	sum.Mod(sum, new(big.Int).Lsh(big.NewInt(1), 160))
	return common.BigToAddress(sum)
}

// readConfigFlags reads the current featureFlags from the L2 config precompile.
func readConfigFlags(
	t devtest.T,
	client *ethclient.Client,
	artifact *foundry.Artifact,
) *big.Int {
	data, err := artifact.ABI.Pack("getConfig")
	t.Require().NoError(err, "pack config read")
	output, err := client.CallContract(t.Ctx(), ethereum.CallMsg{To: &sysgo.XLayerConfig, Data: data}, nil)
	t.Require().NoError(err, "read config")
	values, err := artifact.ABI.Unpack("getConfig", output)
	t.Require().NoError(err, "decode config")
	flags, ok := values[0].(*big.Int)
	t.Require().True(ok, "decode config flags")
	return flags
}

// waitForConfigEffective waits until the L2 precompile reports the config submitted with
// effectiveBlock as the current one.
func waitForConfigEffective(
	t devtest.T,
	client *ethclient.Client,
	artifact *foundry.Artifact,
	effectiveBlock uint64,
) {
	data, err := artifact.ABI.Pack("getConfig")
	t.Require().NoError(err, "pack config read")
	deadline := time.Now().Add(configTestTimeout)
	for time.Now().Before(deadline) {
		output, err := client.CallContract(t.Ctx(), ethereum.CallMsg{To: &sysgo.XLayerConfig, Data: data}, nil)
		t.Require().NoError(err, "read config")
		values, err := artifact.ABI.Unpack("getConfig", output)
		t.Require().NoError(err, "decode config")
		current, ok := values[2].(*big.Int)
		t.Require().True(ok, "decode config effective block")
		if bigs.Uint64Strict(current) == effectiveBlock {
			return
		}
		time.Sleep(250 * time.Millisecond)
	}
	t.Require().Fail("timed out waiting for config effective at block %d", effectiveBlock)
}

// featureConfigurator submits single-feature updates to the L1 XLayerSystemConfig and waits for
// the resulting force tx to take effect on L2.
type featureConfigurator struct {
	l1           *ethclient.Client
	l2           *ethclient.Client
	key          *ecdsa.PrivateKey
	systemConfig *bind.BoundContract
	l2Artifact   *foundry.Artifact
	lastBlock    uint64
}

func (c *featureConfigurator) set(t devtest.T, id int64, enabled bool, values ...common.Address) {
	head, err := c.l2.BlockNumber(t.Ctx())
	t.Require().NoError(err, "read L2 head")
	effectiveBlock := head + configTestEffectiveMargin
	if effectiveBlock <= c.lastBlock {
		effectiveBlock = c.lastBlock + 1
	}
	configValues := make([][32]byte, 0, len(values))
	for _, value := range values {
		configValues = append(configValues, [32]byte(common.BytesToHash(common.LeftPadBytes(value.Bytes(), 32))))
	}

	chainID, err := c.l1.ChainID(t.Ctx())
	t.Require().NoError(err, "read L1 chain ID")
	opts, err := bind.NewKeyedTransactorWithChainID(c.key, chainID)
	t.Require().NoError(err, "create L1 signer")
	opts.Context = t.Ctx()
	tx, err := c.systemConfig.Transact(
		opts,
		"setFeatureConfig",
		big.NewInt(id),
		enabled,
		new(big.Int).SetUint64(effectiveBlock),
		configValues,
	)
	t.Require().NoError(err, "submit setFeatureConfig(%d, %v)", id, enabled)
	waitMined(t, c.l1, tx)
	c.lastBlock = effectiveBlock
	waitForConfigEffective(t, c.l2, c.l2Artifact, effectiveBlock)
}

func configArtifact(t devtest.T, artifactsDir, path string) *foundry.Artifact {
	artifact, err := foundry.ReadArtifact(filepath.Join(artifactsDir, path))
	t.Require().NoError(err, "read test artifact %s", path)
	return artifact
}

func deployArtifact(
	t devtest.T,
	client *ethclient.Client,
	key *ecdsa.PrivateKey,
	artifact *foundry.Artifact,
	params ...any,
) common.Address {
	chainID, err := client.ChainID(t.Ctx())
	t.Require().NoError(err, "read chain ID")
	nonce, err := client.PendingNonceAt(t.Ctx(), crypto.PubkeyToAddress(key.PublicKey))
	t.Require().NoError(err, "read deploy nonce")
	opts, err := bind.NewKeyedTransactorWithChainID(key, chainID)
	t.Require().NoError(err, "create deploy signer")
	opts.Context = t.Ctx()
	opts.Nonce = new(big.Int).SetUint64(nonce)
	opts.GasLimit = 3_000_000
	address, tx, _, err := bind.DeployContract(opts, artifact.ABI, artifact.Bytecode.Object, client, params...)
	t.Require().NoError(err, "deploy test contract")
	waitMined(t, client, tx)
	return address
}

func submitL2Call(
	t devtest.T,
	client *ethclient.Client,
	key *ecdsa.PrivateKey,
	to common.Address,
	data []byte,
) (*types.Transaction, error) {
	chainID, err := client.ChainID(t.Ctx())
	if err != nil {
		return nil, err
	}
	nonce, err := client.PendingNonceAt(t.Ctx(), crypto.PubkeyToAddress(key.PublicKey))
	if err != nil {
		return nil, err
	}
	tx := types.NewTx(&types.LegacyTx{
		Nonce:    nonce,
		GasPrice: big.NewInt(1_000_000_000),
		Gas:      configTestGasLimit,
		To:       &to,
		Data:     data,
	})
	signed, err := types.SignTx(tx, types.LatestSignerForChainID(chainID), key)
	if err != nil {
		return nil, err
	}
	if err := client.SendTransaction(t.Ctx(), signed); err != nil {
		return nil, err
	}
	return signed, nil
}

func submitSetCodeTx(
	t devtest.T,
	client *ethclient.Client,
	callerKey, authorityKey *ecdsa.PrivateKey,
	authorityNonce uint64,
) (*types.Transaction, error) {
	chainID, err := client.ChainID(t.Ctx())
	if err != nil {
		return nil, err
	}
	callerNonce, err := client.PendingNonceAt(t.Ctx(), crypto.PubkeyToAddress(callerKey.PublicKey))
	if err != nil {
		return nil, err
	}
	auth := types.SetCodeAuthorization{
		ChainID: *uint256.MustFromBig(chainID),
		Address: common.HexToAddress("0x00000000000000000000000000000000000000ab"),
		Nonce:   authorityNonce,
	}
	signedAuth, err := types.SignSetCode(authorityKey, auth)
	if err != nil {
		return nil, err
	}
	txData := &types.SetCodeTx{
		ChainID:   uint256.MustFromBig(chainID),
		Nonce:     callerNonce,
		To:        common.HexToAddress("0x1000000000000000000000000000000000000002"),
		Value:     uint256.NewInt(0),
		Gas:       configTestGasLimit,
		GasFeeCap: uint256.NewInt(1_000_000_000),
		GasTipCap: uint256.NewInt(1_000_000_000),
		AuthList:  []types.SetCodeAuthorization{signedAuth},
	}
	signed, err := types.SignNewTx(callerKey, types.LatestSignerForChainID(chainID), txData)
	if err != nil {
		return nil, err
	}
	if err := client.SendTransaction(t.Ctx(), signed); err != nil {
		return nil, err
	}
	return signed, nil
}

func configTestPaths(t devtest.T) (binary, artifacts string) {
	binary = os.Getenv("RUST_BINARY_PATH_OP_RETH")
	artifacts = os.Getenv("XLAYER_E2E_ARTIFACTS")
	if artifacts == "" {
		artifacts = filepath.Join(os.Getenv("OPTIMISM_ROOT"), "packages", "contracts-bedrock", "forge-artifacts")
	}
	t.Require().NotEmpty(binary, "RUST_BINARY_PATH_OP_RETH must point to the xlayer-reth binary")
	t.Require().NotEmpty(artifacts, "XLAYER_E2E_ARTIFACTS or OPTIMISM_ROOT must be set")
	return binary, artifacts
}

func TestXLayerConfigPrecompileFeatureGates(t *testing.T) {
	if os.Getenv("RUST_BINARY_PATH_OP_RETH") == "" || os.Getenv("XLAYER_E2E_ARTIFACTS") == "" {
		t.Skip("set RUST_BINARY_PATH_OP_RETH and XLAYER_E2E_ARTIFACTS to run the XLayer config devnet test")
	}
	dt := devtest.SerialT(t)
	binary, artifactsDir := configTestPaths(dt)

	opts := []presets.Option{
		presets.WithLocalContractSourcesAt(artifactsDir),
		presets.WithOpRethOption(sysgo.OpRethWithExtraArgs("--rollup.allow-gasless")),
		presets.WithDeployerOptions(func(t devtest.T, keys devkeys.Keys, builder intentbuilder.Builder) {
			deployer, err := keys.Address(sysgo.XLayerSystemConfigDeployerKey)
			t.Require().NoError(err, "derive XLayerSystemConfig deployer")
			builder.L1().WithPrefundedAccount(deployer, *eth.HundredEther.ToU256())
			for keyID := configTestOwnerKey; keyID <= configTestOwnerKey+6; keyID++ {
				owner, err := keys.Address(keyID)
				t.Require().NoError(err, "derive config-test account")
				for _, l2 := range builder.L2s() {
					l2.WithPrefundedAccount(owner, *eth.OneEther.ToU256())
				}
			}
		}),
	}
	t.Setenv("RUST_BINARY_PATH_OP_RETH", binary)
	sys := presets.NewXLayer(dt, opts...)

	l2, err := ethclient.DialContext(dt.Ctx(), sys.L2EL.Escape().UserRPC())
	dt.Require().NoError(err, "dial L2")
	t.Cleanup(l2.Close)
	l1, err := ethclient.DialContext(dt.Ctx(), sys.L1EL.Escape().UserRPC())
	dt.Require().NoError(err, "dial L1")
	t.Cleanup(l1.Close)

	keys := sys.L2Chain.Escape().Keys()
	stateArtifact := configArtifact(dt, artifactsDir, sysgo.XLayerConfigArtifact)
	stateContract := bind.NewBoundContract(sysgo.XLayerConfig, stateArtifact.ABI, l2, l2, l2)

	var authorizedValues []any
	dt.Require().NoError(stateContract.Call(&bind.CallOpts{Context: dt.Ctx()}, &authorizedValues, "authorizedCaller"))
	authorized, ok := authorizedValues[0].(common.Address)
	dt.Require().True(ok, "decode authorized caller")
	dt.Require().Equal(l1ToL2Alias(sysgo.XLayerDevnetSystemConfig), authorized,
		"precompile must trust the aliased devnet XLayerSystemConfig")

	// Empty config state uses devnet legacy defaults, so PQ precompiles are installed.
	mldsaOutput, err := l2.CallContract(dt.Ctx(), ethereum.CallMsg{To: &configTestMLDSAAddress}, nil)
	dt.Require().NoError(err, "legacy default ML-DSA precompile must execute")
	dt.Require().Equal(make([]byte, 32), mldsaOutput, "empty ML-DSA input must return false")

	// Deploy XLayerSystemConfig on L1 at the address the devnet precompile trusts.
	deployerKey := keys.Secret(sysgo.XLayerSystemConfigDeployerKey)
	deployerNonce, err := l1.PendingNonceAt(dt.Ctx(), crypto.PubkeyToAddress(deployerKey.PublicKey))
	dt.Require().NoError(err, "read deployer nonce")
	dt.Require().Zero(deployerNonce, "XLayerSystemConfig deployer must be unused")
	systemConfigArtifact := configArtifact(dt, artifactsDir, sysgo.XLayerSystemConfigArtifact)
	proxyArtifact := configArtifact(
		dt,
		artifactsDir,
		"TransparentUpgradeableProxy.sol/TransparentUpgradeableProxy.json",
	)
	portalOutput, err := l1.CallContract(dt.Ctx(), ethereum.CallMsg{
		To:   ptrTo(sys.L2Chain.Escape().Deployment().SystemConfigProxyAddr()),
		Data: configTestSelector("optimismPortal()"),
	}, nil)
	dt.Require().NoError(err, "read OptimismPortal address")
	portal := common.BytesToAddress(portalOutput)
	owner := crypto.PubkeyToAddress(deployerKey.PublicKey)
	implementation := deployArtifact(dt, l1, deployerKey, systemConfigArtifact)
	systemConfig := deployArtifact(dt, l1, deployerKey, proxyArtifact, implementation, owner, []byte{})
	dt.Require().Equal(sysgo.XLayerDevnetSystemConfig, systemConfig, "unexpected XLayerSystemConfig address")

	configurator := &featureConfigurator{
		l1:           l1,
		l2:           l2,
		key:          deployerKey,
		systemConfig: bind.NewBoundContract(systemConfig, systemConfigArtifact.ABI, l1, l1, l1),
		l2Artifact:   stateArtifact,
	}

	initData, err := systemConfigArtifact.ABI.Pack("initialize", owner, portal, sysgo.XLayerConfig)
	dt.Require().NoError(err, "pack XLayerSystemConfig initialization")
	sendL1Call(dt, l1, deployerKey, systemConfig, initData)

	gaslessOwnerKey := keys.Secret(configTestOwnerKey)
	gaslessOwner := crypto.PubkeyToAddress(gaslessOwnerKey.PublicKey)
	policyArtifact := configArtifact(dt, artifactsDir, "XLayerEoaPolicyMock.sol/XLayerEoaPolicyMock.json")
	verifierArtifact := configArtifact(dt, artifactsDir, "XLayerEcrecoverVerifierMock.sol/XLayerEcrecoverVerifierMock.json")
	policy := deployArtifact(dt, l2, gaslessOwnerKey, policyArtifact)
	verifier := deployArtifact(dt, l2, gaslessOwnerKey, verifierArtifact)
	sendL2Call(dt, l2, gaslessOwnerKey, policy, configTestSelector("initialize()"))

	// Prepare all baseline features while bit 0 is clear. L2 keeps using the chain legacy
	// defaults, so enabling bit 0 last produces one complete explicit baseline with no window.
	for _, id := range []int64{1, 2, 3, 4} {
		configurator.set(dt, id, true)
		dt.Require().Equal(
			uint64(0x1e),
			bigs.Uint64Strict(readConfigFlags(dt, l2, stateArtifact)),
			"bit-0-off config must keep legacy defaults",
		)
	}
	configurator.set(dt, 0, true)
	dt.Require().Equal(
		uint64(0x1f),
		bigs.Uint64Strict(readConfigFlags(dt, l2, stateArtifact)),
		"first explicit config must include the complete devnet baseline",
	)

	for _, call := range [][]byte{
		packAddressCall("initialize(address)", gaslessOwner),
		packBoolCall("setGaslessEnabled(bool)", true),
		packGaslessTargetCall(configTestGaslessTarget, true, gaslessAllowance),
	} {
		sendL2Call(dt, l2, gaslessOwnerKey, sysgo.XLayerGaslessWhitelistProxy, call)
	}

	gaslessTx, err := submitGaslessTx(dt, l2, gaslessOwnerKey)
	dt.Require().NoError(err, "submit gasless transaction")
	waitMined(dt, l2, gaslessTx)

	mldsaOutput, err = l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &configTestMLDSAAddress}, nil)
	dt.Require().NoError(err, "registered ML-DSA precompile must execute")
	dt.Require().Equal(make([]byte, 32), mldsaOutput, "empty ML-DSA input must return false")

	configurator.set(dt, 3, false)
	mldsaOutput, err = l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &configTestMLDSAAddress}, nil)
	dt.Require().NoError(err, "unregistered ML-DSA address must behave as an empty account")
	dt.Require().Empty(mldsaOutput, "disabled ML-DSA must not be registered")

	_, err = l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &configTestSLHDSAAddress}, nil)
	dt.Require().NoError(err, "registered SLH-DSA precompile call must succeed")

	senderAKey := keys.Secret(configTestOwnerKey + 1)
	senderBKey := keys.Secret(configTestOwnerKey + 2)
	senderA := crypto.PubkeyToAddress(senderAKey.PublicKey)
	senderB := crypto.PubkeyToAddress(senderBKey.PublicKey)
	disableCall := configTestSelector("setDisabled(address,bool)")
	disableCall = append(disableCall, common.LeftPadBytes(senderA.Bytes(), 32)...)
	disableCall = append(disableCall, common.LeftPadBytes([]byte{1}, 32)...)
	sendL2Call(dt, l2, gaslessOwnerKey, policy, disableCall)
	disableCall = configTestSelector("setDisabled(address,bool)")
	disableCall = append(disableCall, common.LeftPadBytes(senderB.Bytes(), 32)...)
	disableCall = append(disableCall, common.LeftPadBytes([]byte{1}, 32)...)
	sendL2Call(dt, l2, gaslessOwnerKey, policy, disableCall)

	normalTx, err := submitL2Call(dt, l2, senderAKey, configTestGaslessTarget, nil)
	dt.Require().NoError(err, "EOA policy-off transaction must be accepted")
	waitMined(dt, l2, normalTx)

	configurator.set(dt, 5, true, policy)
	blockedTx, err := submitL2Call(dt, l2, senderBKey, configTestGaslessTarget, nil)
	if err == nil {
		waitCtx, cancel := context.WithTimeout(dt.Ctx(), 3*time.Second)
		receipt, waitErr := bind.WaitMined(waitCtx, l2, blockedTx)
		cancel()
		dt.Require().Error(waitErr, "EOA policy transaction must not be mined")
		dt.Require().Nil(receipt, "EOA policy transaction mined unexpectedly")
	}

	disableCall = configTestSelector("setDisabled(address,bool)")
	disableCall = append(disableCall, common.LeftPadBytes(senderB.Bytes(), 32)...)
	disableCall = append(disableCall, common.LeftPadBytes(make([]byte, 32), 32)...)
	sendL2Call(dt, l2, gaslessOwnerKey, policy, disableCall)
	reenabledTx, err := submitL2Call(dt, l2, senderBKey, configTestGaslessTarget, nil)
	dt.Require().NoError(err, "re-enabled EOA transaction must be accepted")
	waitMined(dt, l2, reenabledTx)

	hash := crypto.Keccak256Hash([]byte("xlayer-config-ecrecover"))
	signature, err := crypto.Sign(hash[:], senderAKey)
	dt.Require().NoError(err, "sign ecrecover test input")
	r := common.BytesToHash(signature[:32])
	s := common.BytesToHash(signature[32:64])
	v := signature[64] + 27
	ecrecoverData, err := verifierArtifact.ABI.Pack("recover", hash, v, r, s)
	dt.Require().NoError(err, "pack ecrecover verifier call")

	recoverOff, err := l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &verifier, Data: ecrecoverData}, nil)
	dt.Require().NoError(err, "ecrecover policy-off call")
	var recoveredOff common.Address
	dt.Require().NoError(verifierArtifact.ABI.UnpackIntoInterface(&recoveredOff, "recover", recoverOff))
	dt.Require().Equal(senderA, recoveredOff, "policy-off ecrecover must recover the signer")

	configurator.set(dt, 7, true, policy)
	recoverOn, err := l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &verifier, Data: ecrecoverData}, nil)
	dt.Require().NoError(err, "ecrecover policy-on call")
	var recoveredOn common.Address
	dt.Require().NoError(verifierArtifact.ABI.UnpackIntoInterface(&recoveredOn, "recover", recoverOn))
	dt.Require().Equal(common.Address{}, recoveredOn, "policy-on ecrecover must be blocked")

	authorityDisabledKey := keys.Secret(configTestOwnerKey + 3)
	authorityDisabled := crypto.PubkeyToAddress(authorityDisabledKey.PublicKey)
	disableCall = configTestSelector("setDisabled(address,bool)")
	disableCall = append(disableCall, common.LeftPadBytes(authorityDisabled.Bytes(), 32)...)
	disableCall = append(disableCall, common.LeftPadBytes([]byte{1}, 32)...)
	sendL2Call(dt, l2, gaslessOwnerKey, policy, disableCall)
	configurator.set(dt, 6, true, policy)
	authorityNonce, err := l2.PendingNonceAt(dt.Ctx(), authorityDisabled)
	dt.Require().NoError(err, "read disabled authority nonce")
	setCodeTx, err := submitSetCodeTx(
		dt,
		l2,
		keys.Secret(configTestOwnerKey+5),
		authorityDisabledKey,
		authorityNonce,
	)
	if err == nil {
		waitCtx, cancel := context.WithTimeout(dt.Ctx(), 3*time.Second)
		receipt, waitErr := bind.WaitMined(waitCtx, l2, setCodeTx)
		cancel()
		dt.Require().Error(waitErr, "7702 disabled authority transaction must not be mined")
		dt.Require().Nil(receipt, "7702 disabled authority transaction mined unexpectedly")
	}

	configurator.set(dt, 6, false)
	cleanAuthorityKey := keys.Secret(configTestOwnerKey + 4)
	cleanAuthorityNonce, err := l2.PendingNonceAt(
		dt.Ctx(),
		crypto.PubkeyToAddress(cleanAuthorityKey.PublicKey),
	)
	dt.Require().NoError(err, "read clean authority nonce")
	allowedSetCode, err := submitSetCodeTx(
		dt,
		l2,
		keys.Secret(configTestOwnerKey+6),
		cleanAuthorityKey,
		cleanAuthorityNonce,
	)
	dt.Require().NoError(err, "7702 guard-off transaction must be accepted")
	waitMined(dt, l2, allowedSetCode)

	configurator.set(dt, 7, false)
	recoverOff, err = l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &verifier, Data: ecrecoverData}, nil)
	dt.Require().NoError(err, "ecrecover policy-off call after disabling")
	dt.Require().NoError(verifierArtifact.ABI.UnpackIntoInterface(&recoveredOff, "recover", recoverOff))
	dt.Require().Equal(senderA, recoveredOff, "disabled ecrecover policy must recover the signer")
}

func ptrTo[T any](value T) *T {
	return &value
}
