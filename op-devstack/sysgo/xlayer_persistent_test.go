package sysgo

import (
	"reflect"
	"testing"

	"github.com/ethereum-optimism/optimism/op-service/eth"
)

func TestXLayerNodeNameMapping(t *testing.T) {
	for index := 1; index <= 8; index++ {
		name := XLayerSequencerName(index)
		got, ok := XLayerSequencerIndex(name)
		if !ok || got != index {
			t.Fatalf("sequencer %d mapped to %q/%d/%t", index, name, got, ok)
		}
		name = XLayerRPCName(index)
		got, ok = XLayerRPCIndex(name)
		if !ok || got != index {
			t.Fatalf("RPC %d mapped to %q/%d/%t", index, name, got, ok)
		}
	}
}

func TestXLayerRCSFilterBindingBySequencer(t *testing.T) {
	option := OpRethWithXLayerRCSFilterOptions([]string{"http://rcs1", "http://rcs2"}, 16, 10, 2)
	chainID := eth.ChainIDFromUInt64(XLayerDefaultL2ChainID)

	first := DefaultOpRethConfig()
	option.Apply(nil, NewComponentTarget(XLayerSequencerName(1), chainID), first)
	wantFirst := []string{
		"--rcs-filter.enabled",
		"--rcs-filter.rcs-base-url=http://rcs1",
		"--rcs-filter.max-event-bindings-per-tx=16",
		"--rcs-filter.deny-report-window-ms=10",
		"--rcs-filter.deny-report-max-records=2",
	}
	if !reflect.DeepEqual(first.ExtraArgs, wantFirst) {
		t.Fatalf("first sequencer args = %#v, want %#v", first.ExtraArgs, wantFirst)
	}

	second := DefaultOpRethConfig()
	option.Apply(nil, NewComponentTarget(XLayerSequencerName(2), chainID), second)
	if len(second.ExtraArgs) == 0 || second.ExtraArgs[1] != "--rcs-filter.rcs-base-url=http://rcs2" {
		t.Fatalf("second sequencer args = %#v", second.ExtraArgs)
	}

	rpc := DefaultOpRethConfig()
	option.Apply(nil, NewComponentTarget(XLayerRPCName(1), chainID), rpc)
	if len(rpc.ExtraArgs) != 0 {
		t.Fatalf("RPC node unexpectedly received RCS args: %#v", rpc.ExtraArgs)
	}
}

func TestXLayerFlashblocksProducerPort(t *testing.T) {
	chainID := eth.ChainIDFromUInt64(XLayerDefaultL2ChainID)
	target := NewComponentTarget(XLayerSequencerName(1), chainID)

	dynamic := DefaultOpRethConfig()
	xlayerFlashblocksProducerOption().Apply(nil, target, dynamic)
	if !containsArgPair(dynamic.ExtraArgs, "--flashblocks.port", "0") {
		t.Fatalf("unpinned producer must use a dynamic port, got %#v", dynamic.ExtraArgs)
	}

	pinned := DefaultOpRethConfig()
	ports := DefaultXLayerRuntimePorts()
	OpRethWithXLayerRuntimePorts(ports).Apply(nil, target, pinned)
	xlayerFlashblocksProducerOption().Apply(nil, target, pinned)
	for _, arg := range pinned.ExtraArgs {
		if arg == "--flashblocks.port" {
			t.Fatalf("pinned producer must not also request a dynamic port, got %#v", pinned.ExtraArgs)
		}
	}
	if pinned.FlashblocksPort != ports.Sequencers[0].Flashblocks {
		t.Fatalf("flashblocks port = %d, want %d", pinned.FlashblocksPort, ports.Sequencers[0].Flashblocks)
	}
}

func containsArgPair(args []string, flag, value string) bool {
	for i := 0; i+1 < len(args); i++ {
		if args[i] == flag && args[i+1] == value {
			return true
		}
	}
	return false
}
