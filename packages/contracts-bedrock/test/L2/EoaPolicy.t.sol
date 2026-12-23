// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import { Test } from "forge-std/Test.sol";
import { TransparentUpgradeableProxy } from
    "@openzeppelin/contracts-v5/proxy/transparent/TransparentUpgradeableProxy.sol";
import { OwnableUpgradeable } from "@openzeppelin/contracts-upgradeable-v5/access/OwnableUpgradeable.sol";
import { EoaPolicy } from "src/L2/EoaPolicy.sol";
import { XLayerDelegateWhitelist } from "src/L2/XLayerDelegateWhitelist.sol";

contract RegularCaller {
    function disable(EoaPolicy policy) external {
        policy.disableEoaSign();
    }
}

/// @dev Opens the tx-scoped ecrecover allowance for itself and then reverts.
contract RevertingAllower {
    function allowThenRevert(EoaPolicy policy) external {
        policy.enableEcrecoverForTx();
        revert("rollback");
    }
}

contract EoaPolicyTest is Test {
    event PolicyEnabledSet(bool enabled);
    event EoaSignDisabled(address indexed account);
    event EoaSignEnabled(address indexed account);
    event EcrecoverEnabledForTx(address indexed account);
    event EcrecoverDisabledForTx(address indexed account);

    EoaPolicy internal implementation;
    EoaPolicy internal policy;
    XLayerDelegateWhitelist internal whitelistImplementation;
    XLayerDelegateWhitelist internal whitelist;

    address internal owner = makeAddr("owner");
    address internal proxyAdminOwner = makeAddr("proxyAdminOwner");
    address internal nonOwner = makeAddr("nonOwner");
    address internal delegate = makeAddr("delegate");
    address internal unknownDelegate = makeAddr("unknownDelegate");
    address internal eoa = makeAddr("eoa");

    function setUp() public {
        whitelistImplementation = new XLayerDelegateWhitelist();
        whitelist = XLayerDelegateWhitelist(
            address(
                new TransparentUpgradeableProxy(
                    address(whitelistImplementation),
                    proxyAdminOwner,
                    abi.encodeCall(XLayerDelegateWhitelist.initialize, (owner))
                )
            )
        );

        implementation = new EoaPolicy(address(whitelist));
        policy = EoaPolicy(
            address(
                new TransparentUpgradeableProxy(
                    address(implementation), proxyAdminOwner, abi.encodeCall(EoaPolicy.initialize, (owner))
                )
            )
        );

        vm.startPrank(owner);
        whitelist.setWhitelistEnabled(true);
        whitelist.setAllowedDelegate(delegate, true);
        policy.setPolicyEnabled(true);
        vm.stopPrank();
    }

    function testImplementationCannotBeInitialized() public {
        vm.expectRevert();
        implementation.initialize(owner);
    }

    function testOnlyOwnerCanEnablePolicy() public {
        vm.expectRevert(abi.encodeWithSelector(OwnableUpgradeable.OwnableUnauthorizedAccount.selector, nonOwner));
        vm.prank(nonOwner);
        policy.setPolicyEnabled(false);
    }

    function testDelegatedEoaCanDisableAndEnableSign() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegate));

        vm.prank(eoa);
        policy.disableEoaSign();
        assertTrue(policy.isEoaSignDisabled(eoa));

        vm.prank(eoa);
        policy.enableEoaSign();
        assertFalse(policy.isEoaSignDisabled(eoa));
    }

    function testDisableRejectsUnknownDelegate() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", unknownDelegate));

        vm.expectRevert(abi.encodeWithSelector(EoaPolicy.DelegateNotAllowed.selector, eoa));
        vm.prank(eoa);
        policy.disableEoaSign();
    }

    function testRegularContractCannotDisable() public {
        RegularCaller caller = new RegularCaller();
        vm.expectRevert(abi.encodeWithSelector(EoaPolicy.DelegateNotAllowed.selector, address(caller)));
        caller.disable(policy);
    }

    function testDisabledPolicyRejectsDisable() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegate));
        vm.prank(owner);
        policy.setPolicyEnabled(false);

        vm.expectRevert(EoaPolicy.PolicyDisabled.selector);
        vm.prank(eoa);
        policy.disableEoaSign();
    }

    function testEcrecoverTxScopeRequiresDisabledSign() public {
        vm.expectRevert(abi.encodeWithSelector(EoaPolicy.EoaSignNotDisabled.selector, eoa));
        vm.prank(eoa);
        policy.enableEcrecoverForTx();
    }

    function testEcrecoverTxScopeCanBeEnabledForDisabledEoa() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegate));
        vm.prank(eoa);
        policy.disableEoaSign();

        vm.prank(eoa);
        policy.enableEcrecoverForTx();
        assertTrue(policy.isEcrecoverEnabledForTx(eoa));
    }

    function testEcrecoverTxScopeCanBeDisabledForDisabledEoa() public {
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegate));
        vm.prank(eoa);
        policy.disableEoaSign();

        vm.prank(eoa);
        policy.enableEcrecoverForTx();
        assertTrue(policy.isEcrecoverEnabledForTx(eoa));

        vm.prank(eoa);
        policy.disableEcrecoverForTx();
        assertFalse(policy.isEcrecoverEnabledForTx(eoa));
    }

    function testDisableEcrecoverForTxWithoutAllowanceIsNoop() public {
        assertFalse(policy.isEcrecoverEnabledForTx(eoa));

        vm.prank(eoa);
        policy.disableEcrecoverForTx();
        assertFalse(policy.isEcrecoverEnabledForTx(eoa));
    }

    function testEoaSignDisabledSlotsAreIsolated() public {
        address other = makeAddr("other");
        vm.etch(eoa, abi.encodePacked(hex"ef0100", delegate));

        vm.prank(eoa);
        policy.disableEoaSign();

        assertTrue(policy.isEoaSignDisabled(eoa));
        assertFalse(policy.isEoaSignDisabled(other));
    }

    function _delegate(address account) internal {
        vm.etch(account, abi.encodePacked(hex"ef0100", delegate));
    }

    /// @dev The Rust `op-revm` policy reader hard-codes these slots; they must never drift.
    function testStorageSlotsMatchRustConstants() public {
        assertEq(keccak256("XLAYER_EOA_ENABLED"), 0xbbd2bb1ae25990e553c061dfce2f6dfe75631151a9cc73564ed5dc376e51ab2b);
        assertEq(
            keccak256("XLAYER_EOA_SIGN_DISABLED"), 0x4cddc5d73c4f329acdcdb5e7ffc23a678b9d3cf0acbabfb935156bf9d8dd9b06
        );
        assertEq(keccak256("XLAYER_ECRECOVER_TX"), 0x3142e8c6be93a73da380ca9dceea492c92eac451c61c19026656f6b111fc925c);

        // Raw storage observed through the proxy, exactly as the Rust reader derives it.
        assertEq(uint256(vm.load(address(policy), keccak256("XLAYER_EOA_ENABLED"))), 1);

        address account = 0x70997970C51812dc3A010C7d01b50e0d17dc79C8;
        _delegate(account);
        vm.prank(account);
        policy.disableEoaSign();
        bytes32 key = keccak256(abi.encode(account, keccak256("XLAYER_EOA_SIGN_DISABLED")));
        assertEq(key, 0x02850c7d634388c98f40e35ca895220db19039290481b23c4787c81fff5e70d0);
        assertEq(uint256(vm.load(address(policy), key)), 1);

        vm.prank(account);
        policy.enableEoaSign();
        assertEq(uint256(vm.load(address(policy), key)), 0);
    }

    function testEventsAreEmitted() public {
        _delegate(eoa);

        vm.expectEmit(address(policy));
        emit PolicyEnabledSet(false);
        vm.prank(owner);
        policy.setPolicyEnabled(false);
        vm.prank(owner);
        policy.setPolicyEnabled(true);

        vm.expectEmit(address(policy));
        emit EoaSignDisabled(eoa);
        vm.prank(eoa);
        policy.disableEoaSign();

        vm.expectEmit(address(policy));
        emit EcrecoverEnabledForTx(eoa);
        vm.prank(eoa);
        policy.enableEcrecoverForTx();

        vm.expectEmit(address(policy));
        emit EcrecoverDisabledForTx(eoa);
        vm.prank(eoa);
        policy.disableEcrecoverForTx();

        vm.expectEmit(address(policy));
        emit EoaSignEnabled(eoa);
        vm.prank(eoa);
        policy.enableEoaSign();
    }

    function testDisableRejectedWhenWhitelistIsDisabled() public {
        _delegate(eoa);
        vm.prank(owner);
        whitelist.setWhitelistEnabled(false);

        vm.expectRevert(abi.encodeWithSelector(EoaPolicy.DelegateNotAllowed.selector, eoa));
        vm.prank(eoa);
        policy.disableEoaSign();
    }

    function testEnableRestoresEvenWhenGlobalPolicyIsOff() public {
        _delegate(eoa);
        vm.prank(eoa);
        policy.disableEoaSign();

        vm.prank(owner);
        policy.setPolicyEnabled(false);

        vm.prank(eoa);
        policy.enableEoaSign();
        assertFalse(policy.isEoaSignDisabled(eoa));
    }

    function testEnableOnlyClearsTheCallersOwnFlag() public {
        address other = makeAddr("other");
        _delegate(eoa);
        _delegate(other);
        vm.prank(eoa);
        policy.disableEoaSign();
        vm.prank(other);
        policy.disableEoaSign();

        vm.prank(eoa);
        policy.enableEoaSign();

        assertFalse(policy.isEoaSignDisabled(eoa));
        assertTrue(policy.isEoaSignDisabled(other));
    }

    function testUnauthorizedCallerCannotEnableAnotherAccount() public {
        address attacker = makeAddr("attacker");
        _delegate(eoa);
        vm.prank(eoa);
        policy.disableEoaSign();

        // `enableEoaSign` takes no account argument: an outsider can only clear its own flag.
        vm.prank(attacker);
        policy.enableEoaSign();
        assertTrue(policy.isEoaSignDisabled(eoa));
    }

    function testTxScopeIsPerCaller() public {
        address other = makeAddr("other");
        _delegate(eoa);
        vm.prank(eoa);
        policy.disableEoaSign();
        vm.prank(eoa);
        policy.enableEcrecoverForTx();

        assertTrue(policy.isEcrecoverEnabledForTx(eoa));
        assertFalse(policy.isEcrecoverEnabledForTx(other));
    }

    function testDisableEcrecoverTxScopeOnlyClearsCaller() public {
        address other = makeAddr("other");
        _delegate(eoa);
        _delegate(other);
        vm.prank(eoa);
        policy.disableEoaSign();
        vm.prank(other);
        policy.disableEoaSign();
        vm.prank(eoa);
        policy.enableEcrecoverForTx();
        vm.prank(other);
        policy.enableEcrecoverForTx();

        vm.prank(eoa);
        policy.disableEcrecoverForTx();

        assertFalse(policy.isEcrecoverEnabledForTx(eoa));
        assertTrue(policy.isEcrecoverEnabledForTx(other));
    }

    function testTxScopeEnableRejectedWhenPolicyDisabled() public {
        _delegate(eoa);
        vm.prank(eoa);
        policy.disableEoaSign();
        vm.prank(owner);
        policy.setPolicyEnabled(false);

        vm.expectRevert(EoaPolicy.PolicyDisabled.selector);
        vm.prank(eoa);
        policy.enableEcrecoverForTx();
    }

    function testTxScopeIsRolledBackOnRevert() public {
        RevertingAllower allower = new RevertingAllower();
        // Make the allower a disabled account so `enableEcrecoverForTx` would otherwise succeed.
        vm.store(
            address(policy),
            keccak256(abi.encode(address(allower), keccak256("XLAYER_EOA_SIGN_DISABLED"))),
            bytes32(uint256(1))
        );
        assertTrue(policy.isEoaSignDisabled(address(allower)));

        vm.expectRevert("rollback");
        allower.allowThenRevert(policy);

        assertFalse(policy.isEcrecoverEnabledForTx(address(allower)));
    }
}
