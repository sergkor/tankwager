// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Test} from "forge-std/Test.sol";
import {MatchEscrow} from "../src/MatchEscrow.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";

abstract contract MatchEscrowBase is Test {
    uint256 internal constant STAKE = 10e6;
    uint256 internal constant START_BALANCE = 1_000e6;
    bytes32 internal constant ID = keccak256("match 1");

    MockUSDC internal usdc;
    MatchEscrow internal escrow;

    address internal owner = makeAddr("owner");
    address internal feeRecipient = makeAddr("feeRecipient");
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal mallory = makeAddr("mallory");
    address internal signer;
    uint256 internal signerKey;

    function setUp() public virtual {
        (signer, signerKey) = makeAddrAndKey("resultSigner");
        usdc = new MockUSDC();
        escrow = new MatchEscrow(address(usdc), owner, signer, feeRecipient);
        _fund(alice);
        _fund(bob);
        _fund(mallory);
    }

    function _fund(address player) internal {
        usdc.mint(player, START_BALANCE);
        vm.prank(player);
        usdc.approve(address(escrow), type(uint256).max);
    }

    function _create(bytes32 id, uint256 stake) internal {
        vm.prank(alice);
        escrow.createMatch(id, stake);
    }

    function _start(bytes32 id, uint256 stake) internal {
        _create(id, stake);
        vm.prank(bob);
        escrow.joinMatch(id);
    }

    function _sign(uint256 key, MatchEscrow target, bytes32 id, address winner) internal view returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, target.hashResult(id, winner));
        return abi.encodePacked(r, s, v);
    }

    function _sign(bytes32 id, address winner) internal view returns (bytes memory) {
        return _sign(signerKey, escrow, id, winner);
    }

    function _status(bytes32 id) internal view returns (MatchEscrow.Status) {
        return escrow.getMatch(id).status;
    }

    function _assertStatus(bytes32 id, MatchEscrow.Status expected) internal view {
        assertEq(uint256(_status(id)), uint256(expected), "status");
    }
}
