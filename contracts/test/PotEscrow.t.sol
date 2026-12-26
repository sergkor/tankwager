// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {IERC20Errors} from "@openzeppelin/contracts/interfaces/draft-IERC6093.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {PotEscrow} from "../src/PotEscrow.sol";
import {PotEscrowBase} from "./PotEscrowBase.sol";

/// @notice Creating, joining and cancelling matches, tickets, and the owner's settings.
contract PotEscrowTest is PotEscrowBase {
    // ------------------------------------------------------ Creating, joining

    function test_CreateDepositsForTheHost() public {
        bytes memory ticket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);
        vm.expectEmit(address(escrow));
        emit PotEscrow.MatchCreated(ID, alice, DEPOSIT, ALICE_ELO);
        vm.prank(alice);
        escrow.createMatch(ID, DEPOSIT, ALICE_ELO, _expiry(), ticket);

        PotEscrow.Match memory m = escrow.getMatch(ID);
        assertEq(m.host, alice);
        assertEq(m.hostElo, ALICE_ELO);
        assertEq(m.hostDeposit, DEPOSIT);
        assertEq(m.opponent, address(0));
        assertEq(m.refundableAt, 0);
        _assertStatus(ID, PotEscrow.Status.Open);
        assertEq(usdc.balanceOf(address(escrow)), DEPOSIT);
        assertEq(escrow.totalBalance(), 0);
    }

    function test_JoinFixesRisksAndCreditsTheRest() public {
        _create(ID, DEPOSIT);
        bytes memory ticket = _ticket(ID, bob, OPPONENT_SEAT, BOB_ELO);
        vm.expectEmit(address(escrow));
        emit PotEscrow.MatchJoined(ID, bob, DEPOSIT, BOB_ELO, ALICE_RISK, BOB_RISK, block.timestamp + 1 hours);
        vm.expectEmit(address(escrow));
        emit PotEscrow.BalanceCredited(ID, bob, 8_009_593);
        vm.prank(bob);
        escrow.joinMatch(ID, DEPOSIT, BOB_ELO, _expiry(), ticket);

        PotEscrow.Match memory m = escrow.getMatch(ID);
        assertEq(m.opponent, bob);
        assertEq(m.opponentElo, BOB_ELO);
        assertEq(m.opponentDeposit, DEPOSIT);
        assertEq(m.hostRisk, ALICE_RISK);
        assertEq(m.opponentRisk, BOB_RISK);
        assertEq(m.refundableAt, block.timestamp + 1 hours);
        _assertStatus(ID, PotEscrow.Status.Active);
        assertEq(escrow.balances(alice), 0);
        assertEq(escrow.balances(bob), DEPOSIT - BOB_RISK);
        assertEq(escrow.totalBalance(), DEPOSIT - BOB_RISK);
        assertEq(usdc.balanceOf(address(escrow)), 2 * DEPOSIT);
    }

    function test_OpponentCanDepositLessThanTheHost() public {
        _create(ID, DEPOSIT);
        _join(ID, 1e6);

        PotEscrow.Match memory m = escrow.getMatch(ID);
        assertEq(m.opponentRisk, 1e6);
        assertEq(m.hostRisk, 5_024_096); // 1 USDC * 8340 / 1660, rounded down
        assertEq(escrow.balances(alice), DEPOSIT - 5_024_096);
        assertEq(escrow.balances(bob), 0);
    }

    function test_QuoteAndChanceMatchTheMatch() public {
        _start(ID);
        (uint256 hostRisk, uint256 opponentRisk) = escrow.quote(uint64(DEPOSIT), ALICE_ELO, uint64(DEPOSIT), BOB_ELO);
        PotEscrow.Match memory m = escrow.getMatch(ID);
        assertEq(hostRisk, m.hostRisk);
        assertEq(opponentRisk, m.opponentRisk);
        assertEq(escrow.winChance(ALICE_ELO, BOB_ELO), 8_340);
        assertEq(escrow.winChance(BOB_ELO, ALICE_ELO), 1_660);
    }

    function test_RevertWhen_IdWasUsedBefore() public {
        bytes memory ticket = _ticket(ID, bob, HOST_SEAT, BOB_ELO);
        _create(ID, DEPOSIT);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.MatchAlreadyExists.selector, ID));
        vm.prank(bob);
        escrow.createMatch(ID, DEPOSIT, BOB_ELO, _expiry(), ticket);

        vm.prank(alice);
        escrow.cancelMatch(ID);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.MatchAlreadyExists.selector, ID));
        vm.prank(bob);
        escrow.createMatch(ID, DEPOSIT, BOB_ELO, _expiry(), ticket);
    }

    function test_RevertWhen_DepositIsOutOfBounds() public {
        bytes memory hostTicket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);
        bytes memory opponentTicket = _ticket(ID, bob, OPPONENT_SEAT, BOB_ELO);
        uint256[3] memory deposits = [uint256(0), 1e6 - 1, 100e6 + 1];
        for (uint256 i = 0; i < deposits.length; i++) {
            vm.expectRevert(_outOfBounds(deposits[i]));
            vm.prank(alice);
            escrow.createMatch(ID, deposits[i], ALICE_ELO, _expiry(), hostTicket);
        }
        _create(ID, 100e6);
        for (uint256 i = 0; i < deposits.length; i++) {
            vm.expectRevert(_outOfBounds(deposits[i]));
            vm.prank(bob);
            escrow.joinMatch(ID, deposits[i], BOB_ELO, _expiry(), opponentTicket);
        }
        _join(ID, 1e6);
    }

    function test_RevertWhen_TheTokenTakesNoDeposit() public {
        bytes memory ticket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);
        vm.prank(alice);
        usdc.approve(address(escrow), DEPOSIT - 1);
        vm.expectRevert(
            abi.encodeWithSelector(
                IERC20Errors.ERC20InsufficientAllowance.selector, address(escrow), DEPOSIT - 1, DEPOSIT
            )
        );
        vm.prank(alice);
        escrow.createMatch(ID, DEPOSIT, ALICE_ELO, _expiry(), ticket);
        _assertStatus(ID, PotEscrow.Status.None);
    }

    function test_RevertWhen_JoiningOwnMatch() public {
        _create(ID, DEPOSIT);
        bytes memory ticket = _ticket(ID, alice, OPPONENT_SEAT, ALICE_ELO);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.CannotJoinOwnMatch.selector, ID));
        vm.prank(alice);
        escrow.joinMatch(ID, DEPOSIT, ALICE_ELO, _expiry(), ticket);
    }

    function test_RevertWhen_JoiningInWrongStatus() public {
        bytes memory ticket = _ticket(ID, mallory, OPPONENT_SEAT, BOB_ELO);
        _expectJoinRevert(ticket, PotEscrow.Status.None);
        _start(ID); // The seat is taken: a second deposit is refused.
        _expectJoinRevert(ticket, PotEscrow.Status.Active);

        bytes32 cancelled = keccak256("cancelled");
        _create(cancelled, DEPOSIT);
        vm.prank(alice);
        escrow.cancelMatch(cancelled);
        ticket = _ticket(cancelled, bob, OPPONENT_SEAT, BOB_ELO);
        vm.expectRevert(_wrongStatus(cancelled, PotEscrow.Status.Cancelled, PotEscrow.Status.Open));
        vm.prank(bob);
        escrow.joinMatch(cancelled, DEPOSIT, BOB_ELO, _expiry(), ticket);
    }

    // --------------------------------------------------------------- Tickets

    function test_TicketWorksInItsLastSecond() public {
        uint40 expiresAt = _expiry();
        bytes memory ticket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);
        vm.warp(expiresAt);
        vm.prank(alice);
        escrow.createMatch(ID, DEPOSIT, ALICE_ELO, expiresAt, ticket);
        _assertStatus(ID, PotEscrow.Status.Open);
    }

    function test_RevertWhen_TicketIsExpired() public {
        uint40 expiresAt = _expiry();
        bytes memory hostTicket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);
        bytes32 open = keccak256("open");
        _create(open, DEPOSIT);
        bytes memory opponentTicket = _ticket(open, bob, OPPONENT_SEAT, BOB_ELO);
        vm.warp(uint256(expiresAt) + 1);

        vm.expectRevert(abi.encodeWithSelector(PotEscrow.TicketExpired.selector, expiresAt));
        vm.prank(alice);
        escrow.createMatch(ID, DEPOSIT, ALICE_ELO, expiresAt, hostTicket);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.TicketExpired.selector, expiresAt));
        vm.prank(bob);
        escrow.joinMatch(open, DEPOSIT, BOB_ELO, expiresAt, opponentTicket);
    }

    function test_RevertWhen_TicketIsForSomethingElse() public {
        uint40 expiresAt = _expiry();
        bytes memory ticket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);

        _expectCreateRevert(mallory, ID, ALICE_ELO, expiresAt, ticket); // another wallet
        _expectCreateRevert(alice, keccak256("other"), ALICE_ELO, expiresAt, ticket); // another match
        _expectCreateRevert(alice, ID, ALICE_ELO - 1, expiresAt, ticket); // another rating
        _expectCreateRevert(alice, ID, ALICE_ELO, expiresAt + 1, ticket); // a longer life
        _expectCreateRevert(alice, ID, ALICE_ELO, expiresAt, _ticket(ID, alice, OPPONENT_SEAT, ALICE_ELO)); // seat 2

        _create(ID, DEPOSIT);
        ticket = _ticket(ID, bob, HOST_SEAT, BOB_ELO);
        vm.expectRevert(PotEscrow.InvalidSignature.selector);
        vm.prank(bob);
        escrow.joinMatch(ID, DEPOSIT, BOB_ELO, expiresAt, ticket); // seat 1
    }

    function test_RevertWhen_TicketSignatureIsInvalid() public {
        (, uint256 otherKey) = makeAddrAndKey("other signer");
        bytes32 digest = escrow.hashTicket(ID, alice, HOST_SEAT, ALICE_ELO, _expiry());
        _expectCreateRevert(alice, ID, ALICE_ELO, _expiry(), _signDigest(otherKey, digest));
        _expectCreateRevert(alice, ID, ALICE_ELO, _expiry(), "");
        _expectCreateRevert(alice, ID, ALICE_ELO, _expiry(), new bytes(65));
    }

    function test_RevertWhen_TicketIsReplayedOnAnotherDeploymentOrChain() public {
        bytes memory ticket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);
        PotEscrow other = new PotEscrow(address(usdc), owner, signer, collector);
        vm.expectRevert(PotEscrow.InvalidSignature.selector);
        vm.prank(alice);
        other.createMatch(ID, DEPOSIT, ALICE_ELO, _expiry(), ticket);

        vm.chainId(8453);
        _expectCreateRevert(alice, ID, ALICE_ELO, _expiry(), ticket);
    }

    // ------------------------------------------------------------ Cancelling

    function test_CancelReturnsTheWholeDeposit() public {
        _create(ID, DEPOSIT);
        vm.expectEmit(address(escrow));
        emit PotEscrow.MatchCancelled(ID, alice, DEPOSIT);
        vm.prank(alice);
        escrow.cancelMatch(ID);

        _assertStatus(ID, PotEscrow.Status.Cancelled);
        assertEq(usdc.balanceOf(alice), START_BALANCE);
        assertEq(usdc.balanceOf(address(escrow)), 0);
        assertEq(escrow.totalBalance(), 0);
    }

    function test_RevertWhen_CancellerIsNotTheHost() public {
        _create(ID, DEPOSIT);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NotPlayer.selector, ID, bob));
        vm.prank(bob);
        escrow.cancelMatch(ID);
    }

    function test_RevertWhen_CancellingInWrongStatus() public {
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.None, PotEscrow.Status.Open));
        vm.prank(alice);
        escrow.cancelMatch(ID);

        _start(ID);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Active, PotEscrow.Status.Open));
        vm.prank(alice);
        escrow.cancelMatch(ID);
    }

    // ----------------------------------------------------------------- Owner

    function test_PauseBlocksCreatingAndJoining() public {
        _create(ID, DEPOSIT);
        bytes memory hostTicket = _ticket(keccak256("new"), alice, HOST_SEAT, ALICE_ELO);
        bytes memory opponentTicket = _ticket(ID, bob, OPPONENT_SEAT, BOB_ELO);
        vm.prank(owner);
        escrow.pause();

        vm.expectRevert(Pausable.EnforcedPause.selector);
        vm.prank(alice);
        escrow.createMatch(keccak256("new"), DEPOSIT, ALICE_ELO, _expiry(), hostTicket);
        vm.expectRevert(Pausable.EnforcedPause.selector);
        vm.prank(bob);
        escrow.joinMatch(ID, DEPOSIT, BOB_ELO, _expiry(), opponentTicket);

        vm.prank(owner);
        escrow.unpause();
        _join(ID, DEPOSIT);
    }

    function test_RevertWhen_SettingsCallerIsNotTheOwner() public {
        bytes[] memory calls = new bytes[](6);
        calls[0] = abi.encodeCall(PotEscrow.setSigner, (mallory));
        calls[1] = abi.encodeCall(PotEscrow.setCollector, (mallory));
        calls[2] = abi.encodeCall(PotEscrow.setDepositBounds, (1e6, 2e6));
        calls[3] = abi.encodeCall(PotEscrow.setTimeout, (1 hours));
        calls[4] = abi.encodeCall(PotEscrow.pause, ());
        calls[5] = abi.encodeCall(PotEscrow.unpause, ());
        for (uint256 i = 0; i < calls.length; i++) {
            vm.prank(mallory);
            (bool ok, bytes memory reason) = address(escrow).call(calls[i]);
            assertFalse(ok);
            assertEq(reason, abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, mallory));
        }
    }

    function test_OwnerCanChangeSettings() public {
        (address newSigner, uint256 newKey) = makeAddrAndKey("new signer");
        bytes memory oldTicket = _ticket(ID, alice, HOST_SEAT, ALICE_ELO);
        vm.startPrank(owner);
        escrow.setSigner(newSigner);
        escrow.setCollector(mallory);
        escrow.setDepositBounds(10_000, 5e6);
        escrow.setTimeout(15 minutes);
        vm.stopPrank();
        assertEq(escrow.signer(), newSigner);
        assertEq(escrow.collector(), mallory);
        assertEq(escrow.timeout(), 15 minutes);

        _expectCreateRevert(alice, ID, ALICE_ELO, _expiry(), oldTicket, 5e6);
        signerKey = newKey;
        _create(ID, 10_000);
        _join(ID, 5e6);
        assertEq(escrow.getMatch(ID).refundableAt, block.timestamp + 15 minutes);
    }

    function test_RevertWhen_SettingsAreInvalid() public {
        vm.startPrank(owner);
        vm.expectRevert(PotEscrow.InvalidAddress.selector);
        escrow.setSigner(address(0));
        vm.expectRevert(PotEscrow.InvalidAddress.selector);
        escrow.setCollector(address(0));
        vm.expectRevert(PotEscrow.InvalidAddress.selector);
        escrow.setCollector(address(escrow));
        vm.expectRevert(PotEscrow.InvalidDepositBounds.selector);
        escrow.setDepositBounds(9_999, 1e6);
        vm.expectRevert(PotEscrow.InvalidDepositBounds.selector);
        escrow.setDepositBounds(2e6, 1e6);
        vm.expectRevert(PotEscrow.InvalidDepositBounds.selector);
        escrow.setDepositBounds(1e6, uint256(type(uint64).max) + 1);
        vm.expectRevert(PotEscrow.InvalidTimeout.selector);
        escrow.setTimeout(15 minutes - 1);
        vm.expectRevert(PotEscrow.InvalidTimeout.selector);
        escrow.setTimeout(24 hours + 1);
        vm.stopPrank();
    }

    function test_RevertWhen_ConstructorArgumentsAreInvalid() public {
        vm.expectRevert(PotEscrow.InvalidAddress.selector);
        new PotEscrow(makeAddr("not a contract"), owner, signer, collector);
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableInvalidOwner.selector, address(0)));
        new PotEscrow(address(usdc), address(0), signer, collector);
        vm.expectRevert(PotEscrow.InvalidAddress.selector);
        new PotEscrow(address(usdc), owner, address(0), collector);
        vm.expectRevert(PotEscrow.InvalidAddress.selector);
        new PotEscrow(address(usdc), owner, signer, address(0));
    }

    function test_OwnershipTransferNeedsAcceptance() public {
        vm.prank(owner);
        escrow.transferOwnership(alice);
        assertEq(escrow.owner(), owner);
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, mallory));
        vm.prank(mallory);
        escrow.acceptOwnership();
        vm.prank(alice);
        escrow.acceptOwnership();
        assertEq(escrow.owner(), alice);
    }

    // --------------------------------------------------------------- Helpers

    function _outOfBounds(uint256 deposit) private pure returns (bytes memory) {
        return abi.encodeWithSelector(PotEscrow.DepositOutOfBounds.selector, deposit, 1e6, 100e6);
    }

    function _expectJoinRevert(bytes memory ticket, PotEscrow.Status current) private {
        vm.expectRevert(_wrongStatus(ID, current, PotEscrow.Status.Open));
        vm.prank(mallory);
        escrow.joinMatch(ID, DEPOSIT, BOB_ELO, _expiry(), ticket);
    }

    function _expectCreateRevert(address player, bytes32 id, uint16 elo, uint40 expiresAt, bytes memory ticket)
        private
    {
        _expectCreateRevert(player, id, elo, expiresAt, ticket, DEPOSIT);
    }

    function _expectCreateRevert(
        address player,
        bytes32 id,
        uint16 elo,
        uint40 expiresAt,
        bytes memory ticket,
        uint256 deposit
    ) private {
        vm.expectRevert(PotEscrow.InvalidSignature.selector);
        vm.prank(player);
        escrow.createMatch(id, deposit, elo, expiresAt, ticket);
    }
}
