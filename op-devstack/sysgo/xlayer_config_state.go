package sysgo

import (
	"github.com/ethereum/go-ethereum/common"

	"github.com/ethereum-optimism/optimism/op-chain-ops/devkeys"
)

// XLayerConfig is the fixed L2 address of the stateful XLayerConfig precompile.
var XLayerConfig = common.HexToAddress("0x786c617965720000000000000000000000000000")

// XLayerConfigArtifact is the Forge artifact containing the precompile ABI.
const XLayerConfigArtifact = "IXLayerConfig.sol/IXLayerConfig.json"

// XLayerSystemConfigArtifact is the Forge artifact of the L1 XLayerSystemConfig.
const XLayerSystemConfigArtifact = "XLayerSystemConfig.sol/XLayerSystemConfig.json"

// XLayerSystemConfigDeployerKey deploys the devnet L1 XLayerSystemConfig: the implementation at
// nonce 0 and the proxy at nonce 1.
const XLayerSystemConfigDeployerKey devkeys.UserKey = 10_100

// XLayerDevnetSystemConfig is the L1 XLayerSystemConfig proxy whose L1-to-L2 alias the devnet
// XLayerConfig precompile trusts: the nonce-1 CREATE address of XLayerSystemConfigDeployerKey.
// It must match XLAYER_DEVNET_SYSTEM_CONFIG in rust/op-revm/src/xlayer_config.rs.
var XLayerDevnetSystemConfig = common.HexToAddress("0x093F5bdD0EaCd298a6775a85896928a07D6b2152")
