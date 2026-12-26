// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {CommonBase} from "forge-std/Base.sol";
import {StdCheats} from "forge-std/StdCheats.sol";
import {StdUtils} from "forge-std/StdUtils.sol";
import {PotEscrow} from "../src/PotEscrow.sol";
import {PotEscrowBase} from "./PotEscrowBase.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";

/// @notice Performs random valid actions: any player, match, rating and deposit, changing settings, pausing and
/// blocked addresses.
contract PotHandler is CommonBase, StdCheats, StdUtils {
    PotEscrow public immutable escrow;
    MockUSDC public immutable usdc;
    address private immutable _owner;
    uint256 private immutable _signerKey;

    bytes32[] public ids;
    address[] public actors;
    mapping(bytes32 action => uint256) public calls;

    constructor(PotEscrow escrow_, MockUSDC usdc_, address owner_, address collector_, uint256 signerKey_) {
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
        actors.push(collector_);
    }

    function idCount() external view returns (uint256) {
        return ids.length;
    }

    function actorCount() external view returns (uint256) {
        return actors.length;
    }

    function create(uint256 playerSeed, uint256 deposit, uint16 elo) external {
        address player = _player(playerSeed);
        if (escrow.paused() || usdc.blocked(player)) return;
        deposit = bound(deposit, escrow.minDeposit(), escrow.maxDeposit());
        usdc.mint(player, deposit);
        bytes32 id = keccak256(abi.encode(ids.length));
        (uint40 expiresAt, bytes memory ticket) = _ticket(id, player, 1, elo);
        vm.prank(player);
        escrow.createMatch(id, deposit, elo, expiresAt, ticket);
        ids.push(id);
        calls["create"]++;
    }

    function join(uint256 idSeed, uint256 playerSeed, uint256 deposit, uint16 elo) external {
        (bytes32 id, PotEscrow.Match memory m, bool found) = _find(idSeed, PotEscrow.Status.Open);
        address player = _player(playerSeed);
        if (!found || escrow.paused() || usdc.blocked(player) || player == m.host) return;
        deposit = bound(deposit, escrow.minDeposit(), escrow.maxDeposit());
        usdc.mint(player, deposit);
        (uint40 expiresAt, bytes memory ticket) = _ticket(id, player, 2, elo);
        vm.prank(player);
        escrow.joinMatch(id, deposit, elo, expiresAt, ticket);
        calls["join"]++;
    }

    function cancel(uint256 idSeed) external {
        (bytes32 id, PotEscrow.Match memory m, bool found) = _find(idSeed, PotEscrow.Status.Open);
        if (!found) return;
        vm.prank(m.host);
        escrow.cancelMatch(id);
        calls["cancel"]++;
    }

    function settle(uint256 idSeed, uint256 result) external {
        (bytes32 id, PotEscrow.Match memory m, bool found) = _find(idSeed, PotEscrow.Status.Active);
        if (!found) return;
        address winner = [m.host, m.opponent, address(0)][result % 3];
        escrow.settle(id, winner, _sign(escrow.hashResult(id, winner)));
        calls["settle"]++;
    }

    function refundExpired(uint256 idSeed, bool byHost) external {
        (bytes32 id, PotEscrow.Match memory m, bool found) = _find(idSeed, PotEscrow.Status.Active);
        if (!found) return;
        if (block.timestamp < m.refundableAt) vm.warp(m.refundableAt);
        vm.prank(byHost ? m.host : m.opponent);
        escrow.refundExpired(id);
        calls["refund"]++;
    }

    function claim(uint256 actorSeed) external {
        address actor = actors[actorSeed % actors.length];
        if (escrow.balances(actor) == 0 || usdc.blocked(actor)) return;
        vm.prank(actor);
        escrow.claim();
        calls["claim"]++;
    }

    function setBlocked(uint256 actorSeed, bool value) external {
        usdc.setBlocked(actors[actorSeed % actors.length], value);
    }

    function changeSettings(uint256 minDeposit, uint256 maxDeposit, uint256 timeout, uint256 pauseSeed) external {
        minDeposit = bound(minDeposit, escrow.LOWEST_MIN_DEPOSIT(), 1_000e6);
        maxDeposit = bound(maxDeposit, minDeposit, 10_000e6);
        vm.startPrank(_owner);
        escrow.setDepositBounds(minDeposit, maxDeposit);
        escrow.setTimeout(bound(timeout, 15 minutes, 24 hours));
        if (escrow.paused()) escrow.unpause();
        else if (pauseSeed % 4 == 0) escrow.pause();
        vm.stopPrank();
    }

    function _player(uint256 seed) private view returns (address) {
        return actors[seed % 4];
    }

    function _ticket(bytes32 id, address player, uint8 seat, uint16 elo) private view returns (uint40, bytes memory) {
        uint40 expiresAt = uint40(block.timestamp + 5 minutes);
        return (expiresAt, _sign(escrow.hashTicket(id, player, seat, elo, expiresAt)));
    }

    function _sign(bytes32 digest) private view returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(_signerKey, digest);
        return abi.encodePacked(r, s, v);
    }

    /// @dev Finds a match with the given status, starting from a random one.
    function _find(uint256 seed, PotEscrow.Status status)
        private
        view
        returns (bytes32 id, PotEscrow.Match memory m, bool found)
    {
        uint256 count = ids.length;
        for (uint256 i = 0; i < count; i++) {
            id = ids[(seed % count + i) % count];
            m = escrow.getMatch(id);
            if (m.status == status) return (id, m, true);
        }
    }
}

contract PotEscrowInvariantTest is PotEscrowBase {
    PotHandler internal handler;

    function setUp() public override {
        super.setUp();
        handler = new PotHandler(escrow, usdc, owner, collector, signerKey);
        targetContract(address(handler));
    }

    /// @notice The contract holds exactly all balances, the deposits of Open matches and the risks of Active ones.
    function invariant_HoldsExactlyWhatItOwes() public view {
        uint256 expected = escrow.totalBalance();
        uint256 count = handler.idCount();
        for (uint256 i = 0; i < count; i++) {
            PotEscrow.Match memory m = escrow.getMatch(handler.ids(i));
            if (m.status == PotEscrow.Status.Open) expected += m.hostDeposit;
            if (m.status == PotEscrow.Status.Active) expected += uint256(m.hostRisk) + m.opponentRisk;
        }
        assertEq(usdc.balanceOf(address(escrow)), expected);
    }

    /// @notice `totalBalance` is the sum of all accounts' balances.
    function invariant_TotalBalanceMatchesAccounts() public view {
        uint256 sum;
        uint256 count = handler.actorCount();
        for (uint256 i = 0; i < count; i++) {
            sum += escrow.balances(handler.actors(i));
        }
        assertEq(escrow.totalBalance(), sum);
    }

    /// @notice Both players of a joined match risk something, but never more than they deposited.
    function invariant_RisksStayWithinDeposits() public view {
        uint256 count = handler.idCount();
        for (uint256 i = 0; i < count; i++) {
            PotEscrow.Match memory m = escrow.getMatch(handler.ids(i));
            if (m.opponent == address(0)) continue;
            assertGt(m.hostRisk, 0);
            assertGt(m.opponentRisk, 0);
            assertLe(m.hostRisk, m.hostDeposit);
            assertLe(m.opponentRisk, m.opponentDeposit);
        }
    }

    /// @dev Shows with `forge test -vv` that the random runs reach every action.
    function afterInvariant() public {
        emit log_named_uint("created", handler.calls("create"));
        emit log_named_uint("joined", handler.calls("join"));
        emit log_named_uint("cancelled", handler.calls("cancel"));
        emit log_named_uint("settled", handler.calls("settle"));
        emit log_named_uint("refunded", handler.calls("refund"));
        emit log_named_uint("claimed", handler.calls("claim"));
    }
}
