package sysgo

import (
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/params"

	"github.com/ethereum-optimism/optimism/op-chain-ops/devkeys"
	"github.com/ethereum-optimism/optimism/op-devstack/stack"
	"github.com/ethereum-optimism/optimism/op-node/rollup"
	"github.com/ethereum-optimism/optimism/op-service/eth"
)

type L2Network struct {
	name       string
	chainID    eth.ChainID
	l1ChainID  eth.ChainID
	genesis    *core.Genesis
	rollupCfg  *rollup.Config
	deployment *L2Deployment
	opcmImpl   common.Address
	mipsImpl   common.Address
	keys       devkeys.Keys
}

func (c *L2Network) Name() string {
	return c.name
}

func (c *L2Network) ChainID() eth.ChainID {
	return c.chainID
}

func (c *L2Network) L1ChainID() eth.ChainID {
	return c.l1ChainID
}

func (c *L2Network) ChainConfig() *params.ChainConfig {
	return c.genesis.Config
}

func (c *L2Network) RollupConfig() *rollup.Config {
	return c.rollupCfg
}

// Genesis returns the chain genesis persisted and used by the runtime.
func (c *L2Network) Genesis() *core.Genesis {
	return c.genesis
}

func (c *L2Network) Deployment() stack.L2Deployment {
	return c.deployment
}

// XLayerSystemContractAddresses returns the deployed system contract addresses
// captured by the XLayer persistent runtime.
func (c *L2Network) XLayerSystemContractAddresses() map[string]common.Address {
	if c.deployment == nil {
		return nil
	}
	return map[string]common.Address{
		"system_config":               c.deployment.SystemConfigProxyAddr(),
		"dispute_game_factory":        c.deployment.DisputeGameFactoryProxyAddr(),
		"l1_standard_bridge":          c.deployment.L1StandardBridgeProxyAddr(),
		"proxy_admin":                 c.deployment.ProxyAdminAddr(),
		"permissionless_delayed_weth": c.deployment.PermissionlessDelayedWETHProxyAddr(),
	}
}

func (c *L2Network) Keys() devkeys.Keys {
	return c.keys
}
