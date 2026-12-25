// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {CommonBase} from "forge-std/Base.sol";
import {StdCheats} from "forge-std/StdCheats.sol";
import {StdUtils} from "forge-std/StdUtils.sol";
import {MatchEscrow} from "../src/MatchEscrow.sol";
import {MatchEscrowBase} from "./MatchEscrowBase.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";

/// @notice Performs random valid actions: any player, any match, changing settings, pausing and blocked addresses.
contract EscrowHandler is CommonBase, StdCheats, StdUtils {
    MatchEscrow public immutable escrow;
    MockUSDC public immutable usdc;
    address private immutable _owner;
    uint256 private immutable _signerKey;

    bytes32[] public ids;
    address[] public actors;
    mapping(bytes32 action => uint256) public calls;

    constructor(MatchEscrow escrow_, MockUSDC usdc_, address owner_, address feeRecipient_, uint256 signerKey_) {
        escrow = escrow_;
        usdc = usdc_;
        _owner = owner_;
        _signerKey = signerKey_;
        for (uint256 i = 0; i < 4; i++) {
            address player = makeAddr(string.concat("player", vm.toString(i)));
            actors.push(player);
            vm.prank(player);
            usdc_.approve(address(escrow_), type(uint256).max);
        }
        actors.push(feeRecipient_);
    }

    function idCount() external view returns (uint256) {
        return ids.length;
    }

    function actorCount() external view returns (uint256) {
        return actors.length;
    }

    function create(uint256 playerSeed, uint256 stake) external {
        address player = _player(playerSeed);
        if (escrow.paused() || usdc.blocked(player)) return;
        stake = bound(stake, escrow.minStake(), escrow.maxStake());
        usdc.mint(player, stake);
        bytes32 id = keccak256(abi.encode(ids.length));
        vm.prank(player);
        escrow.createMatch(id, stake);
        ids.push(id);
        calls["create"]++;
    }

    function join(uint256 idSeed, uint256 playerSeed) external {
        (bytes32 id, MatchEscrow.Match memory m, bool found) = _find(idSeed, MatchEscrow.Status.Open);
        address player = _player(playerSeed);
        if (!found || escrow.paused() || usdc.blocked(player) || player == m.player1) return;
        usdc.mint(player, m.stake);
        vm.prank(player);
        escrow.joinMatch(id);
        calls["join"]++;
    }

    function cancel(uint256 idSeed) external {
        (bytes32 id, MatchEscrow.Match memory m, bool found) = _find(idSeed, MatchEscrow.Status.Open);
        if (!found) return;
        vm.prank(m.player1);
        escrow.cancelMatch(id);
        calls["cancel"]++;
    }

    function settle(uint256 idSeed, uint256 result) external {
        (bytes32 id, MatchEscrow.Match memory m, bool found) = _find(idSeed, MatchEscrow.Status.Active);
        if (!found) return;
        address winner = [m.player1, m.player2, address(0)][result % 3];
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey, escrow.hashResult(id, winner));
        escrow.settle(id, winner, abi.encodePacked(r, s, v));
        calls["settle"]++;
    }

    function refundExpired(uint256 idSeed, bool byPlayer1) external {
        (bytes32 id, MatchEscrow.Match memory m, bool found) = _find(idSeed, MatchEscrow.Status.Active);
        if (!found) return;
        if (block.timestamp < m.refundableAt) vm.warp(m.refundableAt);
        vm.prank(byPlayer1 ? m.player1 : m.player2);
        escrow.refundExpired(id);
        calls["refund"]++;
    }

    function setBlocked(uint256 actorSeed, bool value) external {
        usdc.setBlocked(actors[actorSeed % actors.length], value);
    }

    function withdraw(uint256 actorSeed) external {
        address actor = actors[actorSeed % actors.length];
        if (escrow.owed(actor) == 0 || usdc.blocked(actor)) return;
        vm.prank(actor);
        escrow.withdraw();
        calls["withdraw"]++;
    }

    function changeSettings(uint256 minStake, uint256 maxStake, uint256 timeout, uint256 pauseSeed) external {
        minStake = bound(minStake, 1, 1_000e6);
        maxStake = bound(maxStake, minStake, 10_000e6);
        vm.startPrank(_owner);
        escrow.setStakeBounds(minStake, maxStake);
        escrow.setTimeout(bound(timeout, 15 minutes, 24 hours));
        if (escrow.paused()) escrow.unpause();
        else if (pauseSeed % 4 == 0) escrow.pause();
        vm.stopPrank();
    }

    function _player(uint256 seed) private view returns (address) {
        return actors[seed % 4];
    }

    /// @dev Finds a match with the given status, starting from a random one.
    function _find(uint256 seed, MatchEscrow.Status status)
        private
        view
        returns (bytes32 id, MatchEscrow.Match memory m, bool found)
    {
        uint256 count = ids.length;
        for (uint256 i = 0; i < count; i++) {
            id = ids[(seed % count + i) % count];
            m = escrow.getMatch(id);
            if (m.status == status) return (id, m, true);
        }
    }
}

contract MatchEscrowInvariantTest is MatchEscrowBase {
    EscrowHandler internal handler;

    function setUp() public override {
        super.setUp();
        handler = new EscrowHandler(escrow, usdc, owner, feeRecipient, signerKey);
        targetContract(address(handler));
    }

    /// @notice The contract holds exactly the stakes of unfinished matches plus payments waiting to be collected.
    function invariant_BalanceMatchesStakesAndOwed() public view {
        uint256 expected = escrow.totalOwed();
        uint256 count = handler.idCount();
        for (uint256 i = 0; i < count; i++) {
            MatchEscrow.Match memory m = escrow.getMatch(handler.ids(i));
            if (m.status == MatchEscrow.Status.Open) expected += m.stake;
            if (m.status == MatchEscrow.Status.Active) expected += 2 * uint256(m.stake);
        }
        assertEq(usdc.balanceOf(address(escrow)), expected);
    }

    /// @notice `totalOwed` is the sum of what each account is owed.
    function invariant_TotalOwedMatchesAccounts() public view {
        uint256 sum;
        uint256 count = handler.actorCount();
        for (uint256 i = 0; i < count; i++) {
            sum += escrow.owed(handler.actors(i));
        }
        assertEq(escrow.totalOwed(), sum);
    }

    /// @dev Shows with `forge test -vv` that the random runs reach every action.
    function afterInvariant() public {
        emit log_named_uint("created", handler.calls("create"));
        emit log_named_uint("joined", handler.calls("join"));
        emit log_named_uint("cancelled", handler.calls("cancel"));
        emit log_named_uint("settled", handler.calls("settle"));
        emit log_named_uint("refunded", handler.calls("refund"));
        emit log_named_uint("withdrawn", handler.calls("withdraw"));
    }
}
