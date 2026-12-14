// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Script, console2 } from "forge-std/Script.sol";
import { TransparentUpgradeableProxy } from
    "@openzeppelin/contracts-v5/proxy/transparent/TransparentUpgradeableProxy.sol";
import { XLayerSystemConfig } from "src/L1/XLayerSystemConfig.sol";

interface IDeployFactory {
    function deploy(bytes memory initCode, bytes32 salt) external returns (address payable createdContract);

    function getAddress(bytes memory initCode, bytes32 salt) external view returns (address);
}

interface IOwner {
    function owner() external view returns (address);
}

contract DeployXLayerSystemConfig is Script {
    IDeployFactory private constant DEPLOY_FACTORY = IDeployFactory(0xFaC897544659Fb136C064d5428947f5BC9cC1Fa2);

    bytes32 private constant IMPLEMENTATION_SALT = keccak256("XLayerSystemConfig.implementation");
    bytes32 private constant PROXY_SALT = keccak256("XLayerSystemConfig.proxy");

    bytes32 private constant ERC1967_ADMIN_SLOT = 0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103;

    error BroadcasterMustBeOwner(address owner, address sender);
    error UnexpectedImplementationAddress(address expected, address actual);
    error UnexpectedProxyAddress(address expected, address actual);
    error UnexpectedXLayerConfigTarget(address expected, address actual);
    error UnexpectedPortal(address expected, address actual);
    error UnexpectedOwner(address expected, address actual);
    error UnexpectedProxyAdminOwner(address expected, address actual);
    error ProxyAdminNotFound(address proxy);

    function run() external returns (address implementation, address proxy) {
        address owner = vm.envOr("OWNER", msg.sender);
        if (msg.sender != owner) revert BroadcasterMustBeOwner(owner, msg.sender);
        address portal = vm.envAddress("OPTIMISM_PORTAL");
        address initialTarget = vm.envAddress("INITIAL_XLAYER_CONFIG_TARGET");

        bytes memory implementationInitCode = type(XLayerSystemConfig).creationCode;
        address predictedImplementation = DEPLOY_FACTORY.getAddress(implementationInitCode, IMPLEMENTATION_SALT);
        bytes memory proxyInitCode = abi.encodePacked(
            type(TransparentUpgradeableProxy).creationCode, abi.encode(predictedImplementation, owner, bytes(""))
        );
        address predictedProxy = DEPLOY_FACTORY.getAddress(proxyInitCode, PROXY_SALT);

        vm.startBroadcast();

        implementation = address(DEPLOY_FACTORY.deploy(implementationInitCode, IMPLEMENTATION_SALT));
        proxy = address(DEPLOY_FACTORY.deploy(proxyInitCode, PROXY_SALT));
        if (implementation != predictedImplementation) {
            revert UnexpectedImplementationAddress(predictedImplementation, implementation);
        }
        if (proxy != predictedProxy) revert UnexpectedProxyAddress(predictedProxy, proxy);
        XLayerSystemConfig(proxy).initialize(owner, portal, initialTarget);

        vm.stopBroadcast();

        if (XLayerSystemConfig(proxy).owner() != owner) {
            revert UnexpectedOwner(owner, XLayerSystemConfig(proxy).owner());
        }
        if (address(XLayerSystemConfig(proxy).portal()) != portal) {
            revert UnexpectedPortal(portal, address(XLayerSystemConfig(proxy).portal()));
        }
        if (XLayerSystemConfig(proxy).xlayerConfigPrecompile() != initialTarget) {
            revert UnexpectedXLayerConfigTarget(initialTarget, XLayerSystemConfig(proxy).xlayerConfigPrecompile());
        }

        _assertProxyAdminOwner(proxy, owner);

        console2.log("DeployFactory:", address(DEPLOY_FACTORY));
        console2.log("Predicted implementation:", predictedImplementation);
        console2.log("Predicted proxy:", predictedProxy);
        console2.log("SystemConfig implementation:", implementation);
        console2.log("SystemConfig proxy:", proxy);
        console2.log("Portal:", portal);
        console2.log("Initial XLayerConfig target:", initialTarget);
    }

    function _assertProxyAdminOwner(address _proxy, address _owner) internal view {
        address proxyAdmin = address(uint160(uint256(vm.load(_proxy, ERC1967_ADMIN_SLOT))));
        if (proxyAdmin == address(0)) revert ProxyAdminNotFound(_proxy);
        address actualOwner = IOwner(proxyAdmin).owner();
        if (actualOwner != _owner) revert UnexpectedProxyAdminOwner(_owner, actualOwner);
    }
}
