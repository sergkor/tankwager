// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Test} from "forge-std/Test.sol";
import {PotEscrow} from "../src/PotEscrow.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";

/// @notice Alice hosts and is rated 100 above Bob, so with equal deposits she risks 10 USDC and he risks 1.990407.
abstract contract PotEscrowBase is Test {
    uint256 internal constant DEPOSIT = 10e6;
    uint256 internal constant ALICE_RISK = 10e6;
    uint256 internal constant BOB_RISK = 1_990_407;
    uint256 internal constant START_BALANCE = 1_000e6;
    uint16 internal constant ALICE_ELO = 1_100;
    uint16 internal constant BOB_ELO = 1_000;
    uint8 internal constant HOST_SEAT = 1;
    uint8 internal constant OPPONENT_SEAT = 2;
    bytes32 internal constant ID = keccak256("match 1");

    MockUSDC internal usdc;
    PotEscrow internal escrow;

    address internal owner = makeAddr("owner");
    address internal collector = makeAddr("collector");
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal mallory = makeAddr("mallory");
    address internal signer;
    uint256 internal signerKey;

    function setUp() public virtual {
        (signer, signerKey) = makeAddrAndKey("signer");
        usdc = new MockUSDC();
        escrow = new PotEscrow(address(usdc), owner, signer, collector);
        _fund(alice);
        _fund(bob);
        _fund(mallory);
    }

    function _fund(address player) internal {
        usdc.mint(player, START_BALANCE);
        vm.prank(player);
        usdc.approve(address(escrow), type(uint256).max);
    }

    function _expiry() internal view returns (uint40) {
        return uint40(vm.getBlockTimestamp() + 5 minutes);
    }

    function _signDigest(uint256 key, bytes32 digest) internal pure returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, digest);
        return abi.encodePacked(r, s, v);
    }

    /// @dev Reads the contract, so call it before `vm.prank` or `vm.expectRevert`.
    function _ticket(bytes32 id, address player, uint8 seat, uint16 elo) internal view returns (bytes memory) {
        return _signDigest(signerKey, escrow.hashTicket(id, player, seat, elo, _expiry()));
    }

    /// @dev Reads the contract, so call it before `vm.prank` or `vm.expectRevert`.
    function _result(bytes32 id, address winner) internal view returns (bytes memory) {
        return _signDigest(signerKey, escrow.hashResult(id, winner));
    }

    function _create(bytes32 id, uint256 deposit) internal {
        bytes memory ticket = _ticket(id, alice, HOST_SEAT, ALICE_ELO);
        vm.prank(alice);
        escrow.createMatch(id, deposit, ALICE_ELO, _expiry(), ticket);
    }

    function _join(bytes32 id, uint256 deposit) internal {
        bytes memory ticket = _ticket(id, bob, OPPONENT_SEAT, BOB_ELO);
        vm.prank(bob);
        escrow.joinMatch(id, deposit, BOB_ELO, _expiry(), ticket);
    }

    function _start(bytes32 id) internal {
        _create(id, DEPOSIT);
        _join(id, DEPOSIT);
    }

    function _assertStatus(bytes32 id, PotEscrow.Status expected) internal view {
        assertEq(uint256(escrow.getMatch(id).status), uint256(expected), "status");
    }

    function _wrongStatus(bytes32 id, PotEscrow.Status current, PotEscrow.Status required)
        internal
        pure
        returns (bytes memory)
    {
        return abi.encodeWithSelector(PotEscrow.InvalidStatus.selector, id, current, required);
    }
}
