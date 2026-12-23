// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Script, console2 } from "forge-std/Script.sol";
import { XLayerConfigPrecompileMock } from "test/mocks/XLayerConfigPrecompileMock.sol";

interface IDeployFactory {
    function deploy(bytes memory initCode, bytes32 salt) external returns (address payable createdContract);

    function getAddress(bytes memory initCode, bytes32 salt) external view returns (address);
}

contract DeployXLayerConfigMock is Script {
    IDeployFactory private constant DEPLOY_FACTORY = IDeployFactory(0xFaC897544659Fb136C064d5428947f5BC9cC1Fa2);

    bytes32 private constant MOCK_SALT = keccak256("XLayerConfigPrecompileMock");

    error UnexpectedMockAddress(address expected, address actual);

    function run() external returns (address mock) {
        bytes memory initCode = type(XLayerConfigPrecompileMock).creationCode;
        address predicted = DEPLOY_FACTORY.getAddress(initCode, MOCK_SALT);

        vm.startBroadcast();
        mock = address(DEPLOY_FACTORY.deploy(initCode, MOCK_SALT));
        vm.stopBroadcast();

        if (mock != predicted) revert UnexpectedMockAddress(predicted, mock);

        console2.log("DeployFactory:", address(DEPLOY_FACTORY));
        console2.log("Predicted XLayerConfig mock:", predicted);
        console2.log("XLayerConfig mock:", mock);
        console2.log("Mock salt:");
        console2.logBytes32(MOCK_SALT);
    }
}
