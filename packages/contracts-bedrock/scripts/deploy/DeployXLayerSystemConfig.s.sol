// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Script } from "forge-std/Script.sol";
import { TransparentUpgradeableProxy } from
    "@openzeppelin/contracts-v5/proxy/transparent/TransparentUpgradeableProxy.sol";
import { XLayerSystemConfig } from "src/L1/XLayerSystemConfig.sol";

/// @notice Deploys the L1 XLayerSystemConfig implementation and its proxy.
/// @dev The L2 XLayerConfig precompile trusts one hard-coded L1 address per chain. The broadcaster
///      deploys the implementation at its current nonce and the proxy at the next one, so a fresh
///      deployer yields the proxy at its nonce-1 CREATE address. Devnet uses devkey user-key-10100,
///      whose nonce-1 address is 0x093F5bdD0EaCd298a6775a85896928a07D6b2152.
contract DeployXLayerSystemConfig is Script {
    function run() external returns (address implementation, address proxy) {
        address owner = vm.envOr("OWNER", msg.sender);
        address proxyAdminOwner = vm.envOr("PROXY_ADMIN_OWNER", owner);
        address portal = vm.envAddress("OPTIMISM_PORTAL");

        vm.startBroadcast();

        implementation = address(new XLayerSystemConfig());
        proxy = address(
            new TransparentUpgradeableProxy(
                implementation, proxyAdminOwner, abi.encodeCall(XLayerSystemConfig.initialize, (owner, portal))
            )
        );

        vm.stopBroadcast();
    }
}
