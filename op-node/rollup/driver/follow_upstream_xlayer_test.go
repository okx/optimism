package driver

import (
	"context"
	"testing"

	"github.com/ethereum-optimism/optimism/op-node/rollup/sync"
	"github.com/ethereum-optimism/optimism/op-service/eth"
	"github.com/ethereum-optimism/optimism/op-service/log"
	"github.com/ethereum-optimism/optimism/op-service/sources"
	"github.com/ethereum-optimism/optimism/op-service/testlog"
	"github.com/ethereum/go-ethereum/common"
	"github.com/stretchr/testify/require"
)

// X Layer: in skip-l1-check mode the upstream is fully trusted, so followUpstream must return
// the status without verifying any L1 origin against the upstream's L1 view, even when the
// origins would not match.
func TestFollowUpstreamXLayerSkipL1CheckTrustsUpstream(t *testing.T) {
	source := &blockingUpstreamFollowSource{
		status: &sources.FollowStatus{
			LocalSafeL2: eth.L2BlockRef{Number: 3, L1Origin: eth.BlockID{Number: 1, Hash: common.Hash{0xaa}}},
			SafeL2:      eth.L2BlockRef{Number: 2, L1Origin: eth.BlockID{Number: 2, Hash: common.Hash{0xbb}}},
			FinalizedL2: eth.L2BlockRef{Number: 1, L1Origin: eth.BlockID{Number: 3, Hash: common.Hash{0xcc}}},
			CurrentL1:   eth.L1BlockRef{Number: 4, Hash: common.Hash{0xdd}},
		},
		started: make(chan struct{}, 2), // followUpstream runs twice below
		release: make(chan struct{}),
	}
	close(source.release)
	metrics := &followMetricsStub{}
	newDriver := func(skip bool) *Driver {
		return &Driver{
			driverCtx:            context.Background(),
			upstreamFollowSource: source,
			log:                  testlog.Logger(t, log.LevelError),
			metrics:              metrics,
			SyncDeriver: &SyncDeriver{SyncCfg: &sync.Config{
				L2FollowSourceEndpoint:  "http://upstream",
				SkipFollowSourceL1Check: skip,
			}},
		}
	}

	status := newDriver(true).followUpstream()
	require.Same(t, source.status, status)
	require.Empty(t, source.calls, "skip-l1-check must not look up any L1 origin")
	require.Empty(t, metrics.results)

	// Without skip-l1-check the mismatching local-safe L1 origin is rejected.
	require.Nil(t, newDriver(false).followUpstream())
	require.Equal(t, []uint64{1}, source.calls)
	require.Equal(t, []string{"error_l1_mismatch"}, metrics.results)
}

func TestXLayerSkipFollowSourceL1CheckNilSafe(t *testing.T) {
	require.False(t, (&Driver{}).xlayerSkipFollowSourceL1Check())
	require.False(t, (&Driver{SyncDeriver: &SyncDeriver{}}).xlayerSkipFollowSourceL1Check())
}
