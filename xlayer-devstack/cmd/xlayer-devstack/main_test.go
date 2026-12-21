package main

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/ethereum-optimism/optimism/op-devstack/sysgo"
	"github.com/ethereum/go-ethereum/common"
)

func TestConfiguredCodeMatches(t *testing.T) {
	tests := []struct {
		name       string
		current    []byte
		configured string
		want       bool
	}{
		{name: "same code", current: []byte{0x60, 0x0a}, configured: "0x600A", want: true},
		{name: "different code", current: []byte{0x60, 0x0b}, configured: "0x600a", want: false},
		{name: "invalid configured code", current: []byte{0x60, 0x0a}, configured: "0x60zz", want: false},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			if got := configuredCodeMatches(test.current, test.configured); got != test.want {
				t.Fatalf("configuredCodeMatches(%x, %q) = %t, want %t", test.current, test.configured, got, test.want)
			}
		})
	}
}

func TestL2AdditionalGenesisAlloc(t *testing.T) {
	address := common.HexToAddress("0xE4A4592f1757e5D368f466490F40d6829510e73e")
	alloc, err := l2AdditionalGenesisAlloc([]prefundedAccount{
		{Address: address.Hex(), Balance: "0", Code: "0x60006000"},
		{Address: "0x0000000000000000000000000000000000000001", Balance: "10"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(alloc) != 1 {
		t.Fatalf("additional alloc entries=%d, want 1", len(alloc))
	}
	account, ok := alloc[address]
	if !ok || len(account.Code) != 4 || account.Balance == nil || account.Balance.Sign() != 0 {
		t.Fatalf("additional alloc account=%+v exists=%t", account, ok)
	}
	if _, err = l2AdditionalGenesisAlloc([]prefundedAccount{{Address: address.Hex(), Balance: "0", Code: "0x"}}); err == nil {
		t.Fatal("empty additional genesis code was accepted")
	}
}

func TestXLayerNodeNamesRoundTrip(t *testing.T) {
	for index := 1; index <= 8; index++ {
		sequencer := sysgo.XLayerSequencerName(index)
		got, ok := sysgo.XLayerSequencerIndex(sequencer)
		if !ok || got != index {
			t.Fatalf("sequencer name round trip for %d = %q/%d/%t", index, sequencer, got, ok)
		}
		rpc := sysgo.XLayerRPCName(index)
		got, ok = sysgo.XLayerRPCIndex(rpc)
		if !ok || got != index {
			t.Fatalf("RPC name round trip for %d = %q/%d/%t", index, rpc, got, ok)
		}
	}
}

func TestValidatePortsSupportsMultipleNodes(t *testing.T) {
	ports := sysgo.XLayerRuntimePorts{
		L1RPC: 1, L1AuthRPC: 2, L1Beacon: 3,
		Sequencers: []sysgo.XLayerNodePorts{
			{RPC: 4, WS: 5, AuthRPC: 6, P2P: 7, CLRPC: 8, CLP2P: 9, Flashblocks: 10},
			{RPC: 11, WS: 12, AuthRPC: 13, P2P: 14, CLRPC: 15, CLP2P: 16, Flashblocks: 17},
		},
		RPCs: []sysgo.XLayerNodePorts{
			{RPC: 18, WS: 19, AuthRPC: 20, P2P: 21, CLRPC: 22, CLP2P: 23},
		},
	}
	if err := validatePorts(ports); err != nil {
		t.Fatalf("validatePorts() error = %v", err)
	}
}

func TestValidatePortsRejectsCrossNodeDuplicates(t *testing.T) {
	ports := sysgo.XLayerRuntimePorts{
		L1RPC: 1, L1AuthRPC: 2, L1Beacon: 3,
		Sequencers: []sysgo.XLayerNodePorts{
			{RPC: 4, WS: 5, AuthRPC: 6, P2P: 7, CLRPC: 8, CLP2P: 9, Flashblocks: 10},
		},
		RPCs: []sysgo.XLayerNodePorts{
			{RPC: 10, WS: 11, AuthRPC: 12, P2P: 13, CLRPC: 14, CLP2P: 15},
		},
	}
	if err := validatePorts(ports); err == nil {
		t.Fatal("validatePorts() accepted duplicate ports")
	}
}

func TestResetEphemeralRuntimePreservesPersistentData(t *testing.T) {
	root := t.TempDir()
	tempPath := filepath.Join(root, "tmp", "op-conductor-sequencer", "raft")
	dataPath := filepath.Join(root, "data", "l2", "sequencer")
	if err := os.MkdirAll(tempPath, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(dataPath, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(tempPath, "raft.db"), []byte("stale"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dataPath, "chain.db"), []byte("persistent"), 0o600); err != nil {
		t.Fatal(err)
	}

	if err := resetEphemeralRuntime(root); err != nil {
		t.Fatalf("resetEphemeralRuntime() error = %v", err)
	}
	entries, err := os.ReadDir(filepath.Join(root, "tmp"))
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 0 {
		t.Fatalf("ephemeral runtime was not cleared: %v", entries)
	}
	if _, err := os.Stat(filepath.Join(dataPath, "chain.db")); err != nil {
		t.Fatalf("persistent data was removed: %v", err)
	}
}
