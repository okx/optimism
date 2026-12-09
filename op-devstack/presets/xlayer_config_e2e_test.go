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
	"github.com/ethereum-optimism/optimism/op-service/eth"
)

const (
	configTestOwnerKey devkeys.UserKey = 10_001
	configTestTimeout                  = 45 * time.Second
	configTestGasLimit                 = 2_000_000
	gaslessAllowance   uint64          = 16_777_216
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

func waitForVersion(
	t devtest.T,
	contract *bind.BoundContract,
	targetVersion int64,
) *big.Int {
	deadline := time.Now().Add(configTestTimeout)
	for time.Now().Before(deadline) {
		var values []any
		err := contract.Call(&bind.CallOpts{Context: t.Ctx()}, &values, "configVersion")
		t.Require().NoError(err, "read config version")
		current, ok := values[0].(*big.Int)
		t.Require().True(ok, "decode config version")
		if current.Cmp(big.NewInt(targetVersion)) >= 0 {
			return current
		}
		time.Sleep(250 * time.Millisecond)
	}
	t.Require().Fail("timed out waiting for config version")
	return nil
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
) common.Address {
	chainID, err := client.ChainID(t.Ctx())
	t.Require().NoError(err, "read L2 chain ID")
	nonce, err := client.PendingNonceAt(t.Ctx(), crypto.PubkeyToAddress(key.PublicKey))
	t.Require().NoError(err, "read deploy nonce")
	opts, err := bind.NewKeyedTransactorWithChainID(key, chainID)
	t.Require().NoError(err, "create deploy signer")
	opts.Context = t.Ctx()
	opts.Nonce = new(big.Int).SetUint64(nonce)
	opts.GasLimit = 3_000_000
	address, tx, _, err := bind.DeployContract(opts, artifact.ABI, artifact.Bytecode.Object, client)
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

func transactL1Config(
	t devtest.T,
	l1 *ethclient.Client,
	contract *bind.BoundContract,
	key *ecdsa.PrivateKey,
	chainID *big.Int,
	method string,
	args ...any,
) {
	nonce, err := l1.PendingNonceAt(t.Ctx(), crypto.PubkeyToAddress(key.PublicKey))
	t.Require().NoError(err, "read L1 transaction nonce")
	opts, err := bind.NewKeyedTransactorWithChainID(key, chainID)
	t.Require().NoError(err, "create L1 config signer")
	opts.Context = t.Ctx()
	opts.Nonce = new(big.Int).SetUint64(nonce)
	opts.GasLimit = configTestGasLimit
	tx, err := contract.Transact(opts, method, args...)
	t.Require().NoError(err, "submit %s", method)
	waitMined(t, l1, tx)
}

func TestXLayerConfigStateFeatureGates(t *testing.T) {
	if os.Getenv("RUST_BINARY_PATH_OP_RETH") == "" || os.Getenv("XLAYER_E2E_ARTIFACTS") == "" {
		t.Skip("set RUST_BINARY_PATH_OP_RETH and XLAYER_E2E_ARTIFACTS to run the XLayer config devnet test")
	}
	dt := devtest.SerialT(t)
	binary, artifactsDir := configTestPaths(dt)

	opts := []presets.Option{
		presets.WithLocalContractSourcesAt(artifactsDir),
		presets.WithOpRethOption(sysgo.OpRethWithExtraArgs("--rollup.allow-gasless")),
		presets.WithDeployerOptions(func(t devtest.T, keys devkeys.Keys, builder intentbuilder.Builder) {
			for keyID := configTestOwnerKey; keyID <= configTestOwnerKey+6; keyID++ {
				owner, err := keys.Address(keyID)
				t.Require().NoError(err, "derive config-test owner")
				for _, l2 := range builder.L2s() {
					l2.WithPrefundedAccount(owner, *eth.OneEther.ToU256())
				}
			}
		}),
	}
	t.Setenv("RUST_BINARY_PATH_OP_RETH", binary)
	sys := presets.NewXLayer(dt, opts...)

	l1, err := ethclient.DialContext(dt.Ctx(), sys.L1EL.Escape().UserRPC())
	dt.Require().NoError(err, "dial L1")
	t.Cleanup(l1.Close)
	l2, err := ethclient.DialContext(dt.Ctx(), sys.L2EL.Escape().UserRPC())
	dt.Require().NoError(err, "dial L2")
	t.Cleanup(l2.Close)

	keys := sys.L2Chain.Escape().Keys()
	ownerKey := keys.Secret(devkeys.SystemConfigOwner.Key(sys.L2Chain.ChainID().ToBig()))
	owner := crypto.PubkeyToAddress(ownerKey.PublicKey)
	l1ChainID, err := l1.ChainID(dt.Ctx())
	dt.Require().NoError(err, "read L1 chain ID")

	cfgArtifact := configArtifact(dt, artifactsDir, "XLayerSystemConfig.sol/XLayerSystemConfig.json")
	configContract := bind.NewBoundContract(crypto.CreateAddress(owner, 0), cfgArtifact.ABI, l1, l1, l1)
	stateArtifact := configArtifact(dt, artifactsDir, "XLayerConfigState.sol/XLayerConfigState.json")
	stateContract := bind.NewBoundContract(sysgo.XLayerConfigState, stateArtifact.ABI, l2, l2, l2)

	version := waitForVersion(dt, stateContract, 1)
	var featureValues []any
	dt.Require().NoError(stateContract.Call(
		&bind.CallOpts{Context: dt.Ctx()},
		&featureValues,
		"featureWord",
		big.NewInt(0),
	))
	featureWord, ok := featureValues[0].(*big.Int)
	dt.Require().True(ok, "decode feature word")
	dt.Require().Equal(uint(1), featureWord.Bit(0), "config must be enabled")
	dt.Require().Equal(uint(1), featureWord.Bit(1), "gasless baseline must be enabled")
	dt.Require().Equal(uint(1), featureWord.Bit(2), "blacklist baseline must be enabled")

	gaslessOwnerKey := keys.Secret(configTestOwnerKey)
	gaslessOwner := crypto.PubkeyToAddress(gaslessOwnerKey.PublicKey)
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

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setPrecompileEnabled", big.NewInt(1), true)
	version = waitForVersion(dt, stateContract, version.Int64())
	_, err = l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &configTestMLDSAAddress}, nil)
	dt.Require().Error(err, "registered ML-DSA precompile must return its stub error")

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setPrecompileEnabled", big.NewInt(1), false)
	version = waitForVersion(dt, stateContract, version.Int64())
	_, err = l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &configTestMLDSAAddress}, nil)
	dt.Require().NoError(err, "unregistered ML-DSA address must behave as an empty account")

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setPrecompileEnabled", big.NewInt(2), true)
	version = waitForVersion(dt, stateContract, version.Int64())
	_, err = l2.CallContract(dt.Ctx(), ethereum.CallMsg{From: gaslessOwner, To: &configTestSLHDSAAddress}, nil)
	dt.Require().Error(err, "registered SLH-DSA precompile must return its stub error")

	policyArtifact := configArtifact(dt, artifactsDir, "XLayerEoaPolicyMock.sol/XLayerEoaPolicyMock.json")
	verifierArtifact := configArtifact(dt, artifactsDir, "XLayerEcrecoverVerifierMock.sol/XLayerEcrecoverVerifierMock.json")
	policy := deployArtifact(dt, l2, gaslessOwnerKey, policyArtifact)
	verifier := deployArtifact(dt, l2, gaslessOwnerKey, verifierArtifact)
	sendL2Call(dt, l2, gaslessOwnerKey, policy, configTestSelector("initialize()"))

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

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setFeatureAddress", big.NewInt(2), policy)
	version = waitForVersion(dt, stateContract, version.Int64())

	normalTx, err := submitL2Call(dt, l2, senderAKey, configTestGaslessTarget, nil)
	dt.Require().NoError(err, "EOA policy-off transaction must be accepted")
	waitMined(dt, l2, normalTx)

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setFeatureEnabled", big.NewInt(3), true)
	version = waitForVersion(dt, stateContract, version.Int64())
	blockedTx, err := submitL2Call(dt, l2, senderBKey, configTestGaslessTarget, nil)
	if err == nil {
		waitCtx, cancel := context.WithTimeout(dt.Ctx(), 3*time.Second)
		receipt, waitErr := bind.WaitMined(waitCtx, l2, blockedTx)
		cancel()
		dt.Require().Error(waitErr, "EOA policy transaction must not be mined")
		dt.Require().Nil(receipt, "EOA policy transaction mined unexpectedly")
	}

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

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setPrecompileEnabled", big.NewInt(0), true)
	version = waitForVersion(dt, stateContract, version.Int64())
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
	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setFeatureEnabled", big.NewInt(4), true)
	version = waitForVersion(dt, stateContract, version.Int64())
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

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setFeatureEnabled", big.NewInt(4), false)
	version = waitForVersion(dt, stateContract, version.Int64())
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

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setPrecompileEnabled", big.NewInt(0), false)
	version = waitForVersion(dt, stateContract, version.Int64())

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setFeatureEnabled", big.NewInt(1), false)
	version = waitForVersion(dt, stateContract, version.Int64())
	var offFeatureValues []any
	dt.Require().NoError(stateContract.Call(
		&bind.CallOpts{Context: dt.Ctx()},
		&offFeatureValues,
		"featureWord",
		big.NewInt(0),
	))
	offFeatureWord, ok := offFeatureValues[0].(*big.Int)
	dt.Require().True(ok, "decode off feature word")
	dt.Require().Equal(uint(0), offFeatureWord.Bit(1), "gasless feature bit must be cleared")
	time.Sleep(2 * time.Second)
	offTx, submitErr := submitGaslessTx(dt, l2, gaslessOwnerKey)
	if submitErr == nil {
		waitCtx, cancel := context.WithTimeout(dt.Ctx(), 3*time.Second)
		defer cancel()
		receipt, err := bind.WaitMined(waitCtx, l2, offTx)
		dt.Require().Error(err, "gasless-off transaction must not be mined")
		dt.Require().Nil(receipt, "gasless-off transaction mined unexpectedly")
	}

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setFeatureEnabled", big.NewInt(2), false)
	version = waitForVersion(dt, stateContract, version.Int64())
	var blacklistOffValues []any
	dt.Require().NoError(stateContract.Call(
		&bind.CallOpts{Context: dt.Ctx()},
		&blacklistOffValues,
		"featureWord",
		big.NewInt(0),
	))
	blacklistOffWord, ok := blacklistOffValues[0].(*big.Int)
	dt.Require().True(ok, "decode blacklist-off feature word")
	dt.Require().Equal(uint(0), blacklistOffWord.Bit(2), "blacklist feature bit must be cleared")

	version = new(big.Int).Add(version, big.NewInt(1))
	transactL1Config(dt, l1, configContract, ownerKey, l1ChainID, "setFeatureEnabled", big.NewInt(2), true)
	version = waitForVersion(dt, stateContract, version.Int64())
	var blacklistOnValues []any
	dt.Require().NoError(stateContract.Call(
		&bind.CallOpts{Context: dt.Ctx()},
		&blacklistOnValues,
		"featureWord",
		big.NewInt(0),
	))
	blacklistOnWord, ok := blacklistOnValues[0].(*big.Int)
	dt.Require().True(ok, "decode blacklist-on feature word")
	dt.Require().Equal(uint(1), blacklistOnWord.Bit(2), "blacklist feature bit must be restored")
}
