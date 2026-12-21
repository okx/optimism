package devtest

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/ethereum-optimism/optimism/op-service/testreq"
	"github.com/ethereum/go-ethereum/log"
)

// RuntimeT adapts the devstack testing interface for a standalone managed
// process. Temporary directories live beneath baseDir and are intentionally
// retained across process restarts.
type RuntimeT struct {
	P
	baseDir string
	mu      sync.Mutex
	counts  map[string]int
}

// NewRuntimeT creates a managed runtime test handle. Failures panic so the
// launcher can write a failed state and run all registered cleanup functions.
func NewRuntimeT(ctx context.Context, logger log.Logger, baseDir string) *RuntimeT {
	if err := os.MkdirAll(filepath.Join(baseDir, "tmp"), 0o755); err != nil {
		panic(err)
	}
	p := NewP(ctx, logger, func(now bool) {
		if now {
			panic("managed devstack assertion failed")
		}
	}, func() { panic("managed devstack cannot skip") })
	return &RuntimeT{P: p, baseDir: baseDir, counts: make(map[string]int)}
}

func (t *RuntimeT) TempDir() string { return t.TempDirWithPrefix("runtime") }

func (t *RuntimeT) TempDirWithPrefix(prefix string) string {
	prefix = strings.NewReplacer("/", "-", "\\", "-", " ", "-").Replace(strings.TrimSpace(prefix))
	if prefix == "" {
		prefix = "runtime"
	}
	t.mu.Lock()
	index := t.counts[prefix]
	t.counts[prefix] = index + 1
	t.mu.Unlock()
	dir := filepath.Join(t.baseDir, "tmp", fmt.Sprintf("%s-%03d", prefix, index))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		panic(fmt.Errorf("create persistent runtime directory %q: %w", dir, err))
	}
	return dir
}

func (t *RuntimeT) Run(name string, fn func(T)) {
	fn(&runtimeSubT{RuntimeT: t, name: name})
}

func (t *RuntimeT) Parallel()                        {}
func (t *RuntimeT) Gate() *testreq.Assertions        { return t.Require() }
func (t *RuntimeT) Skip(args ...any)                 { panic(fmt.Sprint(args...)) }
func (t *RuntimeT) Skipped() bool                    { return false }
func (t *RuntimeT) Skipf(format string, args ...any) { panic(fmt.Sprintf(format, args...)) }
func (t *RuntimeT) SkipNow()                         { panic("managed devstack cannot skip") }
func (t *RuntimeT) MarkFlaky(string)                 {}
func (t *RuntimeT) Deadline() (time.Time, bool)      { return time.Time{}, false }
func (t *RuntimeT) TestOnly()                        {}
func (t *RuntimeT) WithCtx(ctx context.Context) T {
	return &runtimeSubT{RuntimeT: t, ctx: ctx}
}

type runtimeSubT struct {
	*RuntimeT
	name string
	ctx  context.Context
}

func (t *runtimeSubT) Name() string {
	if t.name != "" {
		return t.RuntimeT.Name() + "/" + t.name
	}
	return t.RuntimeT.Name()
}
func (t *runtimeSubT) Ctx() context.Context {
	if t.ctx != nil {
		return t.ctx
	}
	return t.RuntimeT.Ctx()
}
func (t *runtimeSubT) WithCtx(ctx context.Context) T {
	return &runtimeSubT{RuntimeT: t.RuntimeT, name: t.name, ctx: ctx}
}
func (t *runtimeSubT) Run(name string, fn func(T)) {
	fn(&runtimeSubT{RuntimeT: t.RuntimeT, name: t.Name() + "/" + name})
}
func (t *runtimeSubT) Parallel()                 {}
func (t *runtimeSubT) Gate() *testreq.Assertions { return t.Require() }
func (t *runtimeSubT) TestOnly()                 {}

var _ T = (*RuntimeT)(nil)
var _ T = (*runtimeSubT)(nil)
