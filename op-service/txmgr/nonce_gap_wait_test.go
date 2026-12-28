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

// gapAdmission delays the first nonce until the tail has exceeded the retry
// budget. It records pool admission, rather than goroutine scheduling order.
type gapAdmission struct {
	attempts atomic.Int64
	mu       sync.Mutex
	order    []uint64
}

func newGapAdmissionHarness(t *testing.T) (*testHarness, *gapAdmission) {
	cfg := configWithNumConfs(1)
	cfg.WaitForNonceGap = true
	cfg.MaxRetries = 2
	cfg.ReceiptQueryInterval = time.Millisecond
	cfg.NetworkTimeout = 5 * time.Second
	cfg.RebroadcastInterval.Store(0)
	cfg.ResubmissionTimeout.Store(int64(time.Hour))
	h := newTestHarnessWithConfig(t, cfg)
	admission := new(gapAdmission)
	release, accepted := make(chan struct{}), make(chan struct{})
	var releaseOnce, firstOnce, tailOnce sync.Once
	record := func(tx *types.Transaction) {
		admission.mu.Lock()
		admission.order = append(admission.order, tx.Nonce())
		admission.mu.Unlock()
		hash := tx.Hash()
		h.backend.mine(&hash, tx.GasFeeCap(), tx.BlobGasFeeCap())
	}
	h.backend.setTxSender(func(ctx context.Context, tx *types.Transaction) error {
		if tx.Nonce() == startingNonce {
			select {
			case <-release:
			case <-ctx.Done():
				return ctx.Err()
			}
			firstOnce.Do(func() { record(tx); close(accepted) })
		} else {
			if admission.attempts.Add(1) >= int64(cfg.MaxRetries+4) {
				releaseOnce.Do(func() { close(release) })
			}
			select {
			case <-accepted:
			default:
				return fmt.Errorf("%w: tx nonce %d, gapped nonce %d", core.ErrNonceTooHigh, tx.Nonce(), startingNonce)
			}
			tailOnce.Do(func() { record(tx) })
		}
		return nil
	})
	return h, admission
}

func (a *gapAdmission) assertCompleted(t *testing.T, h *testHarness) {
	require.Greater(t, a.attempts.Load(), int64(h.cfg.MaxRetries))
	a.mu.Lock()
	defer a.mu.Unlock()
	require.Equal(t, []uint64{startingNonce, startingNonce + 1}, a.order)
}

// The queue regression needs no KZG work. A failed tail would cancel the
// predecessor through the real Queue and SimpleTxManager SendAsync paths.
func TestQueueWaitForNonceGap(t *testing.T) {
	h, admission := newGapAdmissionHarness(t)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	queue := NewQueue[int](ctx, h.mgr, 2)
	receipts := make(chan TxReceipt[int], 2)
	queue.Send(0, h.createTxCandidate(), receipts)
	queue.Send(1, h.createTxCandidate(), receipts)
	for range 2 {
		select {
		case r := <-receipts:
			require.NoError(t, r.Err)
			require.NotNil(t, r.Receipt)
		case <-ctx.Done():
			t.Fatalf("queue did not complete: attempts=%d: %v", admission.attempts.Load(), ctx.Err())
		}
	}
	require.NoError(t, queue.Wait())
	admission.assertCompleted(t, h)
}

// Keep real six-plus-three blob coverage, but prepare proofs before starting
// the admission deadline. Race-instrumented KZG can exceed ten seconds on CI.
func TestWaitForNonceGapBlobTransactions(t *testing.T) {
	h, admission := newGapAdmissionHarness(t)
	first := h.createBlobTxCandidate()
	for len(first.Blobs) < 6 {
		first.Blobs = append(first.Blobs, first.Blobs[0])
	}
	tail := h.createBlobTxCandidate()
	tail.Blobs = append(tail.Blobs, tail.Blobs[0])
	setupCtx, setupCancel := context.WithTimeout(context.Background(), time.Minute)
	defer setupCancel()
	tx1, err := h.mgr.prepare(setupCtx, first)
	require.NoError(t, err)
	tx2, err := h.mgr.prepare(setupCtx, tail)
	require.NoError(t, err)
	require.Len(t, tx1.BlobHashes(), 6)
	require.Len(t, tx2.BlobHashes(), 3)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	results := make(chan error, 2)
	for _, tx := range []*types.Transaction{tx1, tx2} {
		go func() {
			receipt, err := h.mgr.sendTx(ctx, tx)
			if err == nil && receipt == nil {
				err = fmt.Errorf("missing receipt for nonce %d", tx.Nonce())
			}
			results <- err
		}()
	}
	for range 2 {
		select {
		case err := <-results:
			require.NoError(t, err)
		case <-ctx.Done():
			t.Fatalf("blob admission did not complete: attempts=%d: %v", admission.attempts.Load(), ctx.Err())
		}
	}
	admission.assertCompleted(t, h)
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
