// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Test } from "forge-std/Test.sol";
import { TransparentUpgradeableProxy } from
    "@openzeppelin/contracts-v5/proxy/transparent/TransparentUpgradeableProxy.sol";
import { OwnableUpgradeable } from "@openzeppelin/contracts-upgradeable-v5/access/OwnableUpgradeable.sol";
import { XLayerDelegateWhitelist } from "src/L2/XLayerDelegateWhitelist.sol";

contract XLayerDelegateWhitelistTest is Test {
    XLayerDelegateWhitelist internal implementation;
    XLayerDelegateWhitelist internal whitelist;

    address internal owner = makeAddr("owner");
    address internal proxyAdminOwner = makeAddr("proxyAdminOwner");
    address internal nonOwner = makeAddr("nonOwner");
    address internal delegate = makeAddr("delegate");
    address internal delegateTwo = makeAddr("delegateTwo");
    address internal eoa = makeAddr("eoa");

    function setUp() public {
        implementation = new XLayerDelegateWhitelist();
        whitelist = XLayerDelegateWhitelist(
            address(
                new TransparentUpgradeableProxy(
                    address(implementation),
                    proxyAdminOwner,
                    abi.encodeCall(XLayerDelegateWhitelist.initialize, (owner))
                )
            )
        );
    }

    function testImplementationCannotBeInitialized() public {
        vm.expectRevert();
        implementation.initialize(owner);
    }

    function testWhitelistIsDisabledByDefault() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegate));
        vm.prank(owner);
        whitelist.setAllowedDelegate(delegate, true);

        assertFalse(whitelist.isAllowed(eoa));
    }

    function testAllowedDelegatedEoa() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegate));
        vm.startPrank(owner);
        whitelist.setAllowedDelegate(delegate, true);
        whitelist.setWhitelistEnabled(true);
        vm.stopPrank();

        assertTrue(whitelist.isAllowed(eoa));
    }

    function testUnknownDelegateIsRejected() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegateTwo));
        vm.startPrank(owner);
        whitelist.setAllowedDelegate(delegate, true);
        whitelist.setWhitelistEnabled(true);
        vm.stopPrank();

        assertFalse(whitelist.isAllowed(eoa));
    }

    function testRegularContractIsRejected() public {
        address regular = address(this);
        vm.startPrank(owner);
        whitelist.setAllowedDelegate(regular, true);
        whitelist.setWhitelistEnabled(true);
        vm.stopPrank();

        assertFalse(whitelist.isAllowed(regular));
    }

    function testInvalidDelegationPrefixIsRejected() public {
        // 23 bytes like a delegation designator, but ordinary bytecode: not an EIP-7702 prefix.
        // (`vm.etch` rejects `0xef01xx` prefixes other than version 00 on the pinned forge.)
        vm.etch(eoa, abi.encodePacked(hex"600100", delegate));
        vm.startPrank(owner);
        whitelist.setAllowedDelegate(delegate, true);
        whitelist.setWhitelistEnabled(true);
        vm.stopPrank();

        assertFalse(whitelist.isAllowed(eoa));
    }

    function testOnlyOwnerCanConfigureWhitelist() public {
        vm.expectRevert(abi.encodeWithSelector(OwnableUpgradeable.OwnableUnauthorizedAccount.selector, nonOwner));
        vm.prank(nonOwner);
        whitelist.setAllowedDelegate(delegate, true);
    }

    function testBatchConfigureDelegates() public {
        XLayerDelegateWhitelist.DelegateConfig[] memory configs = new XLayerDelegateWhitelist.DelegateConfig[](2);
        configs[0] = XLayerDelegateWhitelist.DelegateConfig({ delegate: delegate, allowed: true });
        configs[1] = XLayerDelegateWhitelist.DelegateConfig({ delegate: delegateTwo, allowed: true });

        vm.prank(owner);
        whitelist.batchSetAllowedDelegates(configs);

        assertTrue(whitelist.allowedDelegate(delegate));
        assertTrue(whitelist.allowedDelegate(delegateTwo));
    }

    function testZeroDelegateIsRejected() public {
        vm.expectRevert(XLayerDelegateWhitelist.ZeroAddress.selector);
        vm.prank(owner);
        whitelist.setAllowedDelegate(address(0), true);
    }
}
