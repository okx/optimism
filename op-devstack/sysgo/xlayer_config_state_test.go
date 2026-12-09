package sysgo

import (
	"math/big"
	"testing"

	"github.com/ethereum/go-ethereum/common"
	"github.com/stretchr/testify/require"

	"github.com/ethereum-optimism/optimism/op-devstack/devtest"
)

func TestReadXLayerConfigStateRuntime(t *testing.T) {
	const relPath = "XLayerConfigState.sol/XLayerConfigState.json"

	t.Run("valid artifact returns runtime bytes", func(t *testing.T) {
		dir := t.TempDir()
		writeArtifact(t, dir, relPath, "0x6001600102")
		got, err := readXLayerConfigStateRuntime(dir)
		require.NoError(t, err)
		require.Equal(t, common.FromHex("0x6001600102"), got)
	})

	t.Run("empty artifactsDir is a hard error", func(t *testing.T) {
		_, err := readXLayerConfigStateRuntime("")
		require.Error(t, err)
	})

	t.Run("empty runtime object is a hard error", func(t *testing.T) {
		dir := t.TempDir()
		writeArtifact(t, dir, relPath, "0x")
		_, err := readXLayerConfigStateRuntime(dir)
		require.Error(t, err)
	})
}

func TestInjectXLayerConfigState(t *testing.T) {
	dir := t.TempDir()
	writeArtifact(t, dir, "XLayerConfigState.sol/XLayerConfigState.json", "0x6001600102")
	authorized := common.HexToAddress("0x1111111111111111111111111111111111111111")

	l2 := newXLayerTestL2()
	dt := devtest.SerialT(t)
	injectXLayerConfigState(dt, l2, dir, authorized)

	acct, ok := l2.genesis.Alloc[XLayerConfigState]
	require.True(t, ok)
	require.Equal(t, common.FromHex("0x6001600102"), acct.Code)
	require.Equal(t, big.NewInt(0), acct.Balance)
	require.Equal(t, uint64(1), acct.Nonce)
	require.Equal(t, common.BytesToHash(authorized.Bytes()), acct.Storage[XLayerConfigStateAuthorizedL1Slot])
	require.Equal(t, common.Hash{}, l2.rollupCfg.Genesis.L2.Hash)
}
