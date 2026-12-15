// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Script, console2 } from "forge-std/Script.sol";
import { TransparentUpgradeableProxy } from
    "@openzeppelin/contracts-v5/proxy/transparent/TransparentUpgradeableProxy.sol";
import { EoaPolicy } from "src/L2/EoaPolicy.sol";
import { XLayerDelegateWhitelist } from "src/L2/XLayerDelegateWhitelist.sol";

interface IDeployFactory {
    function deploy(bytes memory initCode, bytes32 salt) external returns (address payable createdContract);

    function getAddress(bytes memory initCode, bytes32 salt) external view returns (address);
}

interface IOwner {
    function owner() external view returns (address);
}

contract DeployEoaPolicy is Script {
    IDeployFactory private constant DEPLOY_FACTORY = IDeployFactory(0xFaC897544659Fb136C064d5428947f5BC9cC1Fa2);

    bytes32 private constant WHITELIST_IMPLEMENTATION_SALT = keccak256("XLayerDelegateWhitelist.implementation");
    bytes32 private constant WHITELIST_PROXY_SALT = keccak256("XLayerDelegateWhitelist.proxy");
    bytes32 private constant POLICY_IMPLEMENTATION_SALT = keccak256("EoaPolicy.implementation");
    bytes32 private constant POLICY_PROXY_SALT = keccak256("EoaPolicy.proxy");

    bytes32 private constant ERC1967_ADMIN_SLOT = 0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103;

    error UnexpectedWhitelistImplementation(address expected, address actual);
    error UnexpectedWhitelistProxy(address expected, address actual);
    error UnexpectedPolicyImplementation(address expected, address actual);
    error UnexpectedPolicyProxy(address expected, address actual);
    error UnexpectedOwner(address expected, address actual);
    error UnexpectedWhitelist(address expected, address actual);
    error ProxyAdminNotFound(address proxy);
    error UnexpectedProxyAdminOwner(address expected, address actual);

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

        bytes memory whitelistImplementationInitCode = type(XLayerDelegateWhitelist).creationCode;
        address predictedWhitelistImplementation =
            DEPLOY_FACTORY.getAddress(whitelistImplementationInitCode, WHITELIST_IMPLEMENTATION_SALT);
        bytes memory whitelistProxyInitCode = abi.encodePacked(
            type(TransparentUpgradeableProxy).creationCode,
            abi.encode(
                predictedWhitelistImplementation, owner, abi.encodeCall(XLayerDelegateWhitelist.initialize, (owner))
            )
        );
        address predictedWhitelistProxy = DEPLOY_FACTORY.getAddress(whitelistProxyInitCode, WHITELIST_PROXY_SALT);

        bytes memory policyImplementationInitCode =
            abi.encodePacked(type(EoaPolicy).creationCode, abi.encode(predictedWhitelistProxy));
        address predictedPolicyImplementation =
            DEPLOY_FACTORY.getAddress(policyImplementationInitCode, POLICY_IMPLEMENTATION_SALT);
        bytes memory policyProxyInitCode = abi.encodePacked(
            type(TransparentUpgradeableProxy).creationCode,
            abi.encode(predictedPolicyImplementation, owner, abi.encodeCall(EoaPolicy.initialize, (owner)))
        );
        address predictedPolicyProxy = DEPLOY_FACTORY.getAddress(policyProxyInitCode, POLICY_PROXY_SALT);

        vm.startBroadcast();

        whitelistImplementation =
            address(DEPLOY_FACTORY.deploy(whitelistImplementationInitCode, WHITELIST_IMPLEMENTATION_SALT));
        whitelistProxy = address(DEPLOY_FACTORY.deploy(whitelistProxyInitCode, WHITELIST_PROXY_SALT));
        policyImplementation = address(DEPLOY_FACTORY.deploy(policyImplementationInitCode, POLICY_IMPLEMENTATION_SALT));
        policyProxy = address(DEPLOY_FACTORY.deploy(policyProxyInitCode, POLICY_PROXY_SALT));

        vm.stopBroadcast();

        if (whitelistImplementation != predictedWhitelistImplementation) {
            revert UnexpectedWhitelistImplementation(predictedWhitelistImplementation, whitelistImplementation);
        }
        if (whitelistProxy != predictedWhitelistProxy) {
            revert UnexpectedWhitelistProxy(predictedWhitelistProxy, whitelistProxy);
        }
        if (policyImplementation != predictedPolicyImplementation) {
            revert UnexpectedPolicyImplementation(predictedPolicyImplementation, policyImplementation);
        }
        if (policyProxy != predictedPolicyProxy) {
            revert UnexpectedPolicyProxy(predictedPolicyProxy, policyProxy);
        }

        if (IOwner(whitelistProxy).owner() != owner) {
            revert UnexpectedOwner(owner, IOwner(whitelistProxy).owner());
        }
        if (IOwner(policyProxy).owner() != owner) {
            revert UnexpectedOwner(owner, IOwner(policyProxy).owner());
        }
        if (address(EoaPolicy(policyProxy).delegateWhitelist()) != whitelistProxy) {
            revert UnexpectedWhitelist(whitelistProxy, address(EoaPolicy(policyProxy).delegateWhitelist()));
        }

        _assertProxyAdminOwner(whitelistProxy, owner);
        _assertProxyAdminOwner(policyProxy, owner);

        console2.log("DeployFactory:", address(DEPLOY_FACTORY));
        console2.log("Predicted whitelist implementation:", predictedWhitelistImplementation);
        console2.log("Predicted whitelist proxy:", predictedWhitelistProxy);
        console2.log("Predicted policy implementation:", predictedPolicyImplementation);
        console2.log("Predicted policy proxy:", predictedPolicyProxy);
        console2.log("Whitelist implementation:", whitelistImplementation);
        console2.log("Whitelist proxy:", whitelistProxy);
        console2.log("Policy implementation:", policyImplementation);
        console2.log("Policy proxy:", policyProxy);
    }

    function _assertProxyAdminOwner(address _proxy, address _owner) internal view {
        address proxyAdmin = address(uint160(uint256(vm.load(_proxy, ERC1967_ADMIN_SLOT))));
        if (proxyAdmin == address(0)) revert ProxyAdminNotFound(_proxy);
        address actualOwner = IOwner(proxyAdmin).owner();
        if (actualOwner != _owner) revert UnexpectedProxyAdminOwner(_owner, actualOwner);
    }
}
