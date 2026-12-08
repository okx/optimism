// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Script } from "forge-std/Script.sol";
import { TransparentUpgradeableProxy } from
    "@openzeppelin/contracts-v5/proxy/transparent/TransparentUpgradeableProxy.sol";
import { EoaPolicy } from "src/L2/EoaPolicy.sol";
import { XLayerDelegateWhitelist } from "src/L2/XLayerDelegateWhitelist.sol";

contract DeployEoaPolicy is Script {
    function run()
        external
        returns (
            address whitelistImplementation,
            address whitelistProxy,
            address policyImplementation,
            address policyProxy
        )
    {
        address owner = vm.envOr("OWNER", msg.sender);

        vm.startBroadcast();

        whitelistImplementation = address(new XLayerDelegateWhitelist());
        whitelistProxy = address(
            new TransparentUpgradeableProxy(
                whitelistImplementation, owner, abi.encodeCall(XLayerDelegateWhitelist.initialize, (owner))
            )
        );

        policyImplementation = address(new EoaPolicy(whitelistProxy));
        policyProxy = address(
            new TransparentUpgradeableProxy(policyImplementation, owner, abi.encodeCall(EoaPolicy.initialize, (owner)))
        );

        vm.stopBroadcast();
    }
}
