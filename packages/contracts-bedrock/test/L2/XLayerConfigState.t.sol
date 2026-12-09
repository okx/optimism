// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Test } from "forge-std/Test.sol";
import { AddressAliasHelper } from "src/vendor/AddressAliasHelper.sol";
import { XLayerConfigState } from "src/L2/XLayerConfigState.sol";

contract XLayerConfigStateTest is Test {
    XLayerConfigState internal state;
    address internal l1SystemConfig = address(0xA11CE);
    address internal aliasedL1SystemConfig;

    function setUp() public {
        state = new XLayerConfigState();
        aliasedL1SystemConfig = AddressAliasHelper.applyL1ToL2Alias(l1SystemConfig);
        vm.store(
            address(state),
            state.AUTHORIZED_L1_SLOT(),
            bytes32(uint256(uint160(l1SystemConfig)))
        );
    }

    function _words(uint256 word0, uint256 word1) internal pure returns (uint256[] memory words) {
        words = new uint256[](2);
        words[0] = word0;
        words[1] = word1;
    }

    function _singleWord(uint256 value) internal pure returns (uint256[] memory words) {
        words = new uint256[](1);
        words[0] = value;
    }

    function test_zeroStateIsLegacyAndRequiresNoInitialization() external view {
        assertEq(state.configVersion(), 0);
        assertEq(state.featureWord(0), 0);
        assertEq(state.precompileWord(0), 0);
        assertEq(state.featureAddress(0), address(0));
        assertEq(state.authorizedL1SystemConfig(), l1SystemConfig);
    }

    function test_applyConfigFromAliasStoresWordsAndAddresses() external {
        uint256[] memory features = _words(
            state.CONTINUATION_BIT() | (1 << 0) | (1 << 1),
            1 << 3
        );
        uint256[] memory precompiles = _singleWord(1);
        address[3] memory addresses;
        addresses[0] = address(0xA11);
        addresses[1] = address(0xB1AC);
        addresses[2] = address(0xE0A);

        vm.prank(aliasedL1SystemConfig);
        state.applyConfig(1, features, precompiles, addresses);

        assertEq(state.configVersion(), 1);
        assertEq(state.featureWord(0), features[0]);
        assertEq(state.featureWord(1), features[1]);
        assertEq(state.precompileWord(0), precompiles[0]);
        assertEq(state.featureAddress(0), addresses[0]);
        assertEq(state.featureAddress(1), addresses[1]);
        assertEq(state.featureAddress(2), addresses[2]);
    }

    function test_rejectsUnauthorizedCaller() external {
        vm.expectRevert(XLayerConfigState.UnauthorizedL1SystemConfig.selector);
        state.applyConfig(1, _singleWord(1), _singleWord(0), [address(0), address(0), address(0)]);
    }

    function test_rejectsNonIncreasingVersion() external {
        address[3] memory addresses;
        vm.startPrank(aliasedL1SystemConfig);
        state.applyConfig(2, _singleWord(1), _singleWord(0), addresses);
        vm.expectRevert(
            abi.encodeWithSelector(
                XLayerConfigState.NonIncreasingConfigVersion.selector,
                2,
                2
            )
        );
        state.applyConfig(2, _singleWord(1), _singleWord(0), addresses);
        vm.stopPrank();
    }

    function test_rejectsInvalidContinuation() external {
        uint256[] memory bad = _words(1, 0);
        address[3] memory addresses;
        vm.prank(aliasedL1SystemConfig);
        vm.expectRevert(abi.encodeWithSelector(XLayerConfigState.InvalidContinuation.selector, 0));
        state.applyConfig(1, bad, _singleWord(0), addresses);
    }
}
