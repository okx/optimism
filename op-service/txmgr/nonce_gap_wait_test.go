package txmgr

import (
	"context"
	"fmt"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/stretchr/testify/require"
)

// A no-gap blob pool rejects the tail while the preceding transaction is being
// admitted. The tail must not exhaust its retry budget and cancel that predecessor.
func TestQueueWaitForNonceGap(t *testing.T) {
	cfg := configWithNumConfs(1)
	cfg.WaitForNonceGap = true
	cfg.MaxRetries = 2
	cfg.ReceiptQueryInterval = time.Millisecond
	cfg.NetworkTimeout = 5 * time.Second
	cfg.RebroadcastInterval.Store(0)
	cfg.ResubmissionTimeout.Store(int64(time.Hour))
	h := newTestHarnessWithConfig(t, cfg)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	release := make(chan struct{})
	accepted := make(chan struct{})
	var releaseOnce sync.Once
	var attempts atomic.Int64
	var mu sync.Mutex
	var order []uint64
	h.backend.setTxSender(func(ctx context.Context, tx *types.Transaction) error {
		if tx.Nonce() == startingNonce {
			select {
			case <-release:
			case <-ctx.Done():
				return ctx.Err()
			}
			mu.Lock()
			order = append(order, tx.Nonce())
			mu.Unlock()
			close(accepted)
		} else {
			n := attempts.Add(1)
			if n == int64(cfg.MaxRetries+4) {
				releaseOnce.Do(func() { close(release) })
			}
			select {
			case <-accepted:
			default:
				return fmt.Errorf("%w: tx nonce %d, gapped nonce %d", core.ErrNonceTooHigh, tx.Nonce(), startingNonce)
			}
			mu.Lock()
			order = append(order, tx.Nonce())
			mu.Unlock()
		}
		hash := tx.Hash()
		h.backend.mine(&hash, tx.GasFeeCap(), tx.BlobGasFeeCap())
		return nil
	})
	queue := NewQueue[int](ctx, h.mgr, 2)
	receipts := make(chan TxReceipt[int], 2)
	first := h.createBlobTxCandidate()
	for len(first.Blobs) < 6 {
		first.Blobs = append(first.Blobs, first.Blobs[0])
	}
	tail := h.createBlobTxCandidate()
	tail.Blobs = append(tail.Blobs, tail.Blobs[0])
	queue.Send(0, first, receipts)
	queue.Send(1, tail, receipts)
	for range 2 {
		select {
		case r := <-receipts:
			require.NoError(t, r.Err)
			require.NotNil(t, r.Receipt)
		case <-ctx.Done():
			t.Fatal(ctx.Err())
		}
	}
	require.NoError(t, queue.Wait())
	require.Greater(t, attempts.Load(), int64(cfg.MaxRetries))
	mu.Lock()
	defer mu.Unlock()
	require.Equal(t, []uint64{startingNonce, startingNonce + 1}, order)
}

func TestWaitForNonceGapCancellation(t *testing.T) {
	testSendVariants(t, func(t *testing.T, send testSendVariantsFn) {
		cfg := configWithNumConfs(1)
		cfg.WaitForNonceGap = true
		cfg.MaxRetries = 2
		h := newTestHarnessWithConfig(t, cfg)
		ctx, cancel := context.WithCancel(context.Background())
		defer cancel()
		var attempts atomic.Int64
		h.backend.setTxSender(func(_ context.Context, _ *types.Transaction) error {
			if attempts.Add(1) > int64(cfg.MaxRetries+3) {
				cancel()
			}
			return fmt.Errorf("rpc rejection: %w", core.ErrNonceTooHigh)
		})
		receipt, err := send(ctx, h, h.createTxCandidate())
		require.ErrorIs(t, err, context.Canceled)
		require.Nil(t, receipt)
		require.Greater(t, attempts.Load(), int64(cfg.MaxRetries))
	})
}

// An operator can bound waiting even if the missing predecessor never arrives.
func TestWaitForNonceGapSendTimeout(t *testing.T) {
	cfg := configWithNumConfs(1)
	cfg.WaitForNonceGap = true
	cfg.MaxRetries = 2
	cfg.TxSendTimeout = 100 * time.Millisecond
	h := newTestHarnessWithConfig(t, cfg)
	var attempts atomic.Int64
	h.backend.setTxSender(func(context.Context, *types.Transaction) error { attempts.Add(1); return core.ErrNonceTooHigh })
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	receipt, err := h.mgr.Send(ctx, h.createTxCandidate())
	require.ErrorIs(t, err, context.DeadlineExceeded)
	require.Nil(t, receipt)
	require.Greater(t, attempts.Load(), int64(cfg.MaxRetries))
}
