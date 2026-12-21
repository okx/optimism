package main

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	"github.com/ethereum/go-ethereum/ethclient"
)

// TestRestartReusesDeployment starts the launcher from an empty directory, runs a
// minimal end-to-end check (the L2 sequencer produces blocks), stops it, starts it
// again, and verifies that nothing was redeployed: the deployment snapshot is
// byte-identical, the genesis hashes are unchanged, and the chain continues from
// its previous height.
//
// It needs a local op-reth binary and the Forge artifacts, so it only runs when
// XLAYER_DEVSTACK_E2E=1, RUST_BINARY_PATH_OP_RETH and OPTIMISM_ROOT are set.
func TestRestartReusesDeployment(t *testing.T) {
	if os.Getenv("XLAYER_DEVSTACK_E2E") != "1" {
		t.Skip("set XLAYER_DEVSTACK_E2E=1 (plus RUST_BINARY_PATH_OP_RETH and OPTIMISM_ROOT) to run")
	}
	for _, name := range []string{"RUST_BINARY_PATH_OP_RETH", "OPTIMISM_ROOT"} {
		if os.Getenv(name) == "" {
			t.Skipf("%s is not set", name)
		}
	}

	bin := filepath.Join(t.TempDir(), "xlayer-devstack")
	build := exec.Command("go", "build", "-o", bin, ".")
	build.Stderr = os.Stderr
	if err := build.Run(); err != nil {
		t.Fatalf("build launcher: %v", err)
	}
	dir := t.TempDir()
	run := func(args ...string) {
		t.Helper()
		cmd := exec.Command(bin, append(args, "--runtime-dir", dir)...)
		cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
		if err := cmd.Run(); err != nil {
			t.Fatalf("xlayer-devstack %v: %v", args, err)
		}
	}
	// Always stop the runtime, even when an assertion fails.
	t.Cleanup(func() { _ = exec.Command(bin, "stop", "--runtime-dir", dir).Run() })

	head := func() uint64 {
		t.Helper()
		state, err := readEndpoints(dir)
		if err != nil {
			t.Fatalf("read endpoints: %v", err)
		}
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		client, err := ethclient.DialContext(ctx, state.Endpoints["l2_sequencer_rpc"])
		if err != nil {
			t.Fatalf("dial sequencer: %v", err)
		}
		defer client.Close()
		deadline := time.Now().Add(60 * time.Second)
		start, err := client.BlockNumber(ctx)
		if err != nil {
			t.Fatalf("block number: %v", err)
		}
		for time.Now().Before(deadline) {
			n, err := client.BlockNumber(ctx)
			if err == nil && n > start {
				return n
			}
			time.Sleep(time.Second)
		}
		t.Fatalf("sequencer did not produce a block after height %d", start)
		return 0
	}
	snapshot := func() ([]byte, map[string]string) {
		t.Helper()
		data, err := os.ReadFile(filepath.Join(dir, "state", "deployment.json"))
		if err != nil {
			t.Fatalf("read deployment snapshot: %v", err)
		}
		state, err := readEndpoints(dir)
		if err != nil {
			t.Fatalf("read endpoints: %v", err)
		}
		return data, state.GenesisHashes
	}

	run("start")
	firstHead := head()
	firstSnapshot, firstHashes := snapshot()
	run("stop")

	run("start")
	secondHead := head()
	secondSnapshot, secondHashes := snapshot()

	if !bytes.Equal(firstSnapshot, secondSnapshot) {
		t.Fatal("deployment snapshot changed across restart: the environment was redeployed")
	}
	a, _ := json.Marshal(firstHashes)
	b, _ := json.Marshal(secondHashes)
	if !bytes.Equal(a, b) {
		t.Fatalf("genesis hashes changed across restart: %s != %s", a, b)
	}
	if secondHead < firstHead {
		t.Fatalf("chain restarted from an earlier height: %d < %d", secondHead, firstHead)
	}
}
