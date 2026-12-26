# PotEscrow Contract Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace `MatchEscrow` with `PotEscrow`: unequal USDC deposits, risks calculated from both ELO ratings, claimable balances, and a 2% fee on winnings only.

**Architecture:** `Odds` is a small pure library that turns ratings into chances and deposits into risks. `PotEscrow` holds the money, checks signed tickets and results, and keeps one claimable balance per account. `ts/signatures.ts` shows the future signing service how to sign.

**Tech Stack:** Solidity 0.8.28, Foundry 1.8.3, OpenZeppelin 5.6.1, TypeScript with viem 2.58.15 and `node:test`

**Spec:** `docs/superpowers/specs/2026-12-25-optional-wallet-usdc-pots-design.md`, section "Contract: `PotEscrow`". This is part 2 of its build order.

**State of the code below:** all of it was compiled and tested in a scratch copy before this plan was written, stage by stage. If something fails, first suspect a copying mistake or a different tool version.

## Global Constraints

- Fee: `loserRisk * 200 / 10000`, a constant, paid to the collector. Deposits, claims, draws and refunds are free.
- Chances are for the whole first-to-6 match, in basis points, capped at 9000. Divisions round down.
- EIP-712 domain: name `PotEscrow`, version `1`, chain ID and contract address.
- `Ticket(bytes32 id,address player,uint8 seat,uint16 elo,uint40 expiresAt)`: seat 1 is the host, seat 2 the opponent.
- `Result(bytes32 id,address winner)`: `winner` is one of the two players, or the zero address for a draw.
- Deposit limits start at 1 and 100 USDC. The refund deadline is 1 hour after joining and is fixed at that moment.
- Pausing stops only creating and joining.
- Testnet only (Base Sepolia). No task deploys anything to a public network or needs a real key.
- No new dependencies. Changes stay inside `contracts/`. Never read or create `contracts/.env`.
- New files pass `forge fmt --check`, and `forge lint` shows no warnings after every task. Until task 6, check only the files of the task: the old `test/MatchEscrow.t.sol` is not formatted for this Foundry version, and task 6 deletes it.
- Work on `gh-pages`, commit locally, do not push. Commit trailers name the model that wrote the commit.

## Decisions beyond the spec

| Decision | Reason |
|---|---|
| The owner cannot set a minimum deposit below 0.01 USDC | With a few units, rounding could make one player's risk zero |
| `signer` and `collector` replace the names `resultSigner` and `feeRecipient` | The signer now also signs tickets, and the spec says collector |
| Deployment settings are renamed to `SIGNER_ADDRESS` and `COLLECTOR_ADDRESS` | Same reason. No `contracts/.env` exists yet, so nothing breaks |
| `quote` and `winChance` are the public view functions | The client can show the contract's own numbers |

## File Structure

| File | Task | Responsibility |
|---|---|---|
| `src/Odds.sol` | 1 | Chances and risks, pure maths |
| `test/Odds.t.sol` | 1 | The table, interpolation, fairness |
| `src/PotEscrow.sol` | 2, 3 | Matches, tickets, results, balances, settings |
| `test/PotEscrowBase.sol` | 2 | Shared setup and signing helpers |
| `test/PotEscrow.t.sol` | 2 | Creating, joining, cancelling, tickets, owner |
| `test/PotEscrowPayout.t.sol` | 3 | Results, refunds, balances, claims |
| `test/PotEscrow.invariant.t.sol` | 4 | Random sequences of actions |
| `ts/signatures.ts`, `ts/signatures.test.ts` | 5 | Signing with viem; replaces `ts/signResult*.ts` |
| `script/Deploy.s.sol`, `test/Deploy.t.sol`, `.env.example`, `README.md` | 6 | Deployment and guide |
| `src/MatchEscrow.sol` and its tests | 6 | Deleted |

All paths are relative to `contracts/`, and so are all commands unless they start with `cd`.


---

### Task 1: Odds

**Files:**
- Create: `src/Odds.sol`
- Test: `test/Odds.t.sol`

**Interfaces:**
- Consumes: nothing.
- Produces: `Odds.winChance(uint256 elo, uint256 opponentElo) returns (uint256)`, `Odds.risks(uint256 hostDeposit, uint256 hostElo, uint256 opponentDeposit, uint256 opponentElo) returns (uint256 hostRisk, uint256 opponentRisk)` and `Odds.BPS` (10000).

- [ ] **Step 1: Write the failing test.** Create `test/Odds.t.sol`:

````solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Test} from "forge-std/Test.sol";
import {Odds} from "../src/Odds.sol";

contract OddsTest is Test {
    function test_ChancesMatchTheTable() public pure {
        uint16[15] memory expected =
            [5000, 5389, 5774, 6152, 6518, 6870, 7206, 7522, 7817, 8090, 8340, 8567, 8771, 8953, 9000];
        for (uint256 i = 0; i < expected.length; i++) {
            assertEq(Odds.winChance(1_000 + i * 10, 1_000), expected[i]);
            assertEq(Odds.winChance(1_000, 1_000 + i * 10), 10_000 - expected[i]);
        }
    }

    function test_ChancesBetweenPointsAreInterpolated() public pure {
        assertEq(Odds.winChance(1_005, 1_000), 5_194); // 5000 + 389 * 5 / 10, rounded down
        assertEq(Odds.winChance(1_132, 1_000), 8_985); // 8953 + 161 * 2 / 10, towards the uncapped 9114
        assertEq(Odds.winChance(1_133, 1_000), 9_000); // 9001, capped
        assertEq(Odds.winChance(65_535, 0), 9_000);
        assertEq(Odds.winChance(0, 65_535), 1_000);
    }

    function test_RisksMatchTheExampleInTheSpec() public pure {
        (uint256 hostRisk, uint256 opponentRisk) = Odds.risks(10e6, 1_100, 10e6, 1_000);
        assertEq(hostRisk, 10e6);
        assertEq(opponentRisk, 1_990_407);
    }

    function test_EqualRatingsRiskTheSmallerDeposit() public pure {
        (uint256 hostRisk, uint256 opponentRisk) = Odds.risks(10e6, 1_000, 25e6, 1_000);
        assertEq(hostRisk, 10e6);
        assertEq(opponentRisk, 10e6);
        (hostRisk, opponentRisk) = Odds.risks(25e6, 1_000, 10e6, 1_000);
        assertEq(hostRisk, 10e6);
        assertEq(opponentRisk, 10e6);
    }

    function testFuzz_ChancesAddUpAndNeverFallWithRating(uint16 elo, uint16 opponentElo) public pure {
        uint256 chance = Odds.winChance(elo, opponentElo);
        assertEq(chance + Odds.winChance(opponentElo, elo), 10_000);
        assertGe(chance, 1_000);
        assertLe(chance, 9_000);
        assertGe(Odds.winChance(uint256(elo) + 1, opponentElo), chance);
    }

    function testFuzz_RisksAreFairAndWithinDeposits(uint64 rawA, uint16 eloA, uint64 rawB, uint16 eloB) public pure {
        uint256 depositA = bound(rawA, 10_000, type(uint64).max);
        uint256 depositB = bound(rawB, 10_000, type(uint64).max);
        (uint256 riskA, uint256 riskB) = Odds.risks(depositA, eloA, depositB, eloB);
        uint256 chanceA = Odds.winChance(eloA, eloB);
        uint256 chanceB = 10_000 - chanceA;

        assertGt(riskA, 0);
        assertGt(riskB, 0);
        assertLe(riskA, depositA);
        assertLe(riskB, depositB);
        assertTrue(riskA == depositA || riskB == depositB, "one player risks everything");
        // Expected gains are equal before the fee, apart from rounding down by less than one unit.
        if (riskA == depositA) {
            assertLe(riskB * chanceA, riskA * chanceB);
            assertLt(riskA * chanceB - riskB * chanceA, chanceA);
        } else {
            assertLe(riskA * chanceB, riskB * chanceA);
            assertLt(riskB * chanceA - riskA * chanceB, chanceB);
        }
        // Swapping the seats changes nothing.
        (uint256 swappedB, uint256 swappedA) = Odds.risks(depositB, eloB, depositA, eloA);
        assertEq(swappedA, riskA);
        assertEq(swappedB, riskB);
    }
}
````

- [ ] **Step 2: Run it and see it fail**

Run: `forge test --match-contract OddsTest`
Expected: compilation fails because `src/Odds.sol` is not found.

- [ ] **Step 3: Create `src/Odds.sol`:**

````solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// @title Odds
/// @notice Turns two ELO ratings into the chance of winning a first-to-6 match, and two deposits into fair risks.
library Odds {
    uint256 internal constant BPS = 10_000;

    /// @dev Highest chance used, so nobody risks more than 9 times what the other player risks.
    uint256 internal constant MAX_CHANCE = 9_000;

    /// @dev Chances of the stronger player in basis points, at rating gaps of 0, 10, 20, ... 140.
    /// A round chance is 1 / (1 + 10^(-gap / 400)), and each point is the chance of winning 6 rounds first.
    /// `ts/signatures.test.ts` recalculates the table.
    bytes30 private constant CHANCES = hex"1388150d168e180819761ad61c261d621e891f9a20942177224322f9239a";
    uint256 private constant STEP = 10;
    uint256 private constant LAST_GAP = 140;

    /// @notice Chance that a player beats an opponent, in basis points. Both players' chances add up to 10000.
    function winChance(uint256 elo, uint256 opponentElo) internal pure returns (uint256) {
        if (elo < opponentElo) return BPS - _strongerChance(opponentElo - elo);
        return _strongerChance(elo - opponentElo);
    }

    /// @notice What each player risks. One risks their whole deposit, and the other the matching part of theirs.
    function risks(uint256 hostDeposit, uint256 hostElo, uint256 opponentDeposit, uint256 opponentElo)
        internal
        pure
        returns (uint256 hostRisk, uint256 opponentRisk)
    {
        uint256 hostChance = winChance(hostElo, opponentElo);
        uint256 opponentChance = BPS - hostChance;
        if (hostDeposit * opponentChance <= opponentDeposit * hostChance) {
            return (hostDeposit, hostDeposit * opponentChance / hostChance);
        }
        return (opponentDeposit * hostChance / opponentChance, opponentDeposit);
    }

    function _strongerChance(uint256 gap) private pure returns (uint256) {
        if (gap >= LAST_GAP) return MAX_CHANCE;
        uint256 index = gap / STEP;
        uint256 low = _point(index);
        uint256 chance = low + (_point(index + 1) - low) * (gap % STEP) / STEP;
        return chance < MAX_CHANCE ? chance : MAX_CHANCE;
    }

    function _point(uint256 index) private pure returns (uint256) {
        // Keeps only the wanted point: the shift moves it to the front, and bytes2 drops the rest.
        // forge-lint: disable-next-line(unsafe-typecast)
        return uint16(bytes2(CHANCES << (index * 16)));
    }
}
````

- [ ] **Step 4: Run the tests**

Run: `forge test --match-contract OddsTest && forge fmt --check src/Odds.sol test/Odds.t.sol && forge lint`
Expected: 6 tests pass, no formatting changes, no lint warnings.

- [ ] **Step 5: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add contracts/src/Odds.sol contracts/test/Odds.t.sol
git commit -m "feat: calculate fair 1v1 risks from ELO ratings" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

### Task 2: Creating, joining and cancelling

**Files:**
- Create: `src/PotEscrow.sol`, `test/PotEscrowBase.sol`
- Test: `test/PotEscrow.t.sol`

**Interfaces:**
- Consumes: `Odds.winChance`, `Odds.risks` and `Odds.BPS` from task 1; the existing `test/mocks/MockUSDC.sol`.
- Produces:
  - `createMatch(bytes32 id, uint256 deposit, uint16 elo, uint40 expiresAt, bytes signature)` and `joinMatch` with the same arguments; `cancelMatch(bytes32 id)`.
  - `getMatch(bytes32)`, `hashTicket(bytes32,address,uint8,uint16,uint40)`, `hashResult(bytes32,address)`, `quote`, `winChance`, `balances(address)`, `totalBalance()`.
  - Private helpers for task 3: `_requireStatus`, `_checkSignature`, `_credit(id, account, amount)`, `_pay(id, to, amount)`.
  - `PotEscrowBase` with `_ticket`, `_result`, `_signDigest`, `_expiry`, `_create`, `_join`, `_start`, `_assertStatus`, `_wrongStatus`.

Results, refunds and claims follow in task 3. Until then the contract declares a few errors and events that it does not use yet.

- [ ] **Step 1: Create the shared test base** `test/PotEscrowBase.sol`:

````solidity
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
````

- [ ] **Step 2: Write the failing tests.** Create `test/PotEscrow.t.sol`:

````solidity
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
````

- [ ] **Step 3: Run them and see them fail**

Run: `forge test --match-contract PotEscrowTest`
Expected: compilation fails because `src/PotEscrow.sol` is not found.

- [ ] **Step 4: Create `src/PotEscrow.sol`:**

````solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Ownable, Ownable2Step} from "@openzeppelin/contracts/access/Ownable2Step.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";
import {EIP712} from "@openzeppelin/contracts/utils/cryptography/EIP712.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {Odds} from "./Odds.sol";

/// @title PotEscrow
/// @notice Holds USDC for 1v1 matches played off-chain. Each player deposits any amount and risks a part of it that
/// fits their chance of winning. Everything a player can take out collects in one balance, which they claim.
/// @dev The game server signs a ticket for every seat, which fixes the player's rating, and one result per match.
/// Supports only tokens that transfer the exact amount, as USDC does.
contract PotEscrow is EIP712, Ownable2Step, Pausable, ReentrancyGuard {
    using SafeERC20 for IERC20;

    enum Status {
        None,
        Open,
        Active,
        Settled,
        Cancelled
    }

    /// @param host Creator of the match.
    /// @param hostElo Host's rating from their ticket.
    /// @param opponentElo Opponent's rating from their ticket, or 0 while Open.
    /// @param refundableAt When either player may take a refund, or 0 while Open. Fixed when the opponent joins.
    /// @param status Current status. An expired match becomes Cancelled, and a draw becomes Settled.
    /// @param opponent Second player, or the zero address while Open.
    /// @param hostDeposit What the host deposited, in token units.
    /// @param opponentDeposit What the opponent deposited, or 0 while Open.
    /// @param hostRisk Part of the host's deposit that they can lose, or 0 while Open.
    /// @param opponentRisk Part of the opponent's deposit that they can lose, or 0 while Open.
    struct Match {
        address host;
        uint16 hostElo;
        uint16 opponentElo;
        uint40 refundableAt;
        Status status;
        address opponent;
        uint64 hostDeposit;
        uint64 opponentDeposit;
        uint64 hostRisk;
        uint64 opponentRisk;
    }

    /// @notice Fee on winnings, in basis points. It is a constant, so it can never be raised.
    uint256 public constant FEE_BPS = 200;

    /// @notice Lowest minimum deposit the owner can set. It is far above the few units where rounding could make a risk zero.
    uint256 public constant LOWEST_MIN_DEPOSIT = 10_000;

    /// @notice Shortest and longest timeouts the owner can set.
    uint256 public constant MIN_TIMEOUT = 15 minutes;
    uint256 public constant MAX_TIMEOUT = 24 hours;

    /// @notice Seat numbers in tickets.
    uint8 public constant HOST_SEAT = 1;
    uint8 public constant OPPONENT_SEAT = 2;

    /// @notice EIP-712 type hashes.
    bytes32 public constant TICKET_TYPEHASH =
        keccak256("Ticket(bytes32 id,address player,uint8 seat,uint16 elo,uint40 expiresAt)");
    bytes32 public constant RESULT_TYPEHASH = keccak256("Result(bytes32 id,address winner)");

    /// @notice The token used for deposits.
    IERC20 public immutable usdc;

    /// @notice Address whose signature is needed on tickets and results.
    address public signer;
    /// @notice Address that receives fees.
    address public collector;
    /// @notice Smallest and largest new deposit, in token units.
    uint256 public minDeposit;
    uint256 public maxDeposit;
    /// @notice Seconds from joining to refund, for matches joined from now on.
    uint256 public timeout;

    /// @notice What each account can claim.
    mapping(address account => uint256 amount) public balances;
    /// @notice Sum of all balances.
    uint256 public totalBalance;

    mapping(bytes32 id => Match) private _matches;

    event MatchCreated(bytes32 indexed id, address indexed host, uint256 deposit, uint16 elo);
    event MatchJoined(
        bytes32 indexed id,
        address indexed opponent,
        uint256 deposit,
        uint16 elo,
        uint256 hostRisk,
        uint256 opponentRisk,
        uint256 refundableAt
    );
    event MatchCancelled(bytes32 indexed id, address indexed host, uint256 deposit);
    /// @param winner The winner, or the zero address for a draw.
    /// @param prize What the winner gained after the fee, or 0 for a draw.
    /// @param fee Amount for the collector.
    event MatchSettled(bytes32 indexed id, address indexed winner, uint256 prize, uint256 fee);
    event MatchExpired(bytes32 indexed id, address indexed caller);
    event BalanceCredited(bytes32 indexed id, address indexed account, uint256 amount);
    event Claimed(address indexed account, uint256 amount);
    event SignerUpdated(address indexed previousSigner, address indexed newSigner);
    event CollectorUpdated(address indexed previousCollector, address indexed newCollector);
    event DepositBoundsUpdated(uint256 minDeposit, uint256 maxDeposit);
    event TimeoutUpdated(uint256 timeout);

    error InvalidAddress();
    error InvalidDepositBounds();
    error InvalidTimeout();
    error MatchAlreadyExists(bytes32 id);
    error DepositOutOfBounds(uint256 deposit, uint256 minDeposit, uint256 maxDeposit);
    error InvalidStatus(bytes32 id, Status current, Status required);
    error CannotJoinOwnMatch(bytes32 id);
    error NotPlayer(bytes32 id, address caller);
    error InvalidWinner(bytes32 id, address winner);
    error TicketExpired(uint256 expiresAt);
    error InvalidSignature();
    error NotExpired(bytes32 id, uint256 refundableAt);
    error NothingToClaim(address account);

    /// @param usdc_ Token used for deposits.
    /// @param owner_ Account that can change settings and pause new matches.
    /// @param signer_ Address of the key that signs tickets and results.
    /// @param collector_ Address that receives fees.
    constructor(address usdc_, address owner_, address signer_, address collector_)
        EIP712("PotEscrow", "1")
        Ownable(owner_)
    {
        if (usdc_.code.length == 0) revert InvalidAddress();
        usdc = IERC20(usdc_);
        _setSigner(signer_);
        _setCollector(collector_);
        _setDepositBounds(1e6, 100e6);
        _setTimeout(1 hours);
    }

    // ---------------------------------------------------------------- Players

    /// @notice Creates a match and deposits for the host. Needs a token approval for `deposit`.
    /// @param id Unique match id from the ticket. Ids can never be reused.
    /// @param deposit Amount to deposit, in token units.
    /// @param elo Caller's rating from the ticket.
    /// @param expiresAt Last second in which the ticket is valid.
    /// @param signature EIP-712 signature of the caller's ticket for seat 1.
    function createMatch(bytes32 id, uint256 deposit, uint16 elo, uint40 expiresAt, bytes calldata signature)
        external
        nonReentrant
        whenNotPaused
    {
        Match storage m = _matches[id];
        if (m.status != Status.None) revert MatchAlreadyExists(id);
        _checkDeposit(deposit);
        _checkTicket(id, HOST_SEAT, elo, expiresAt, signature);

        m.host = msg.sender;
        m.hostElo = elo;
        // forge-lint: disable-next-line(unsafe-typecast)
        m.hostDeposit = uint64(deposit); // `_setDepositBounds` keeps `maxDeposit` within uint64.
        m.status = Status.Open;
        emit MatchCreated(id, msg.sender, deposit, elo);

        usdc.safeTransferFrom(msg.sender, address(this), deposit);
    }

    /// @notice Joins an Open match with any deposit within the limits. Needs a token approval for `deposit`.
    /// @dev Fixes both risks and the refund deadline. What a player does not risk is added to their balance at once.
    /// @param id Match to join.
    /// @param deposit Amount to deposit, in token units. It can differ from the host's.
    /// @param elo Caller's rating from the ticket.
    /// @param expiresAt Last second in which the ticket is valid.
    /// @param signature EIP-712 signature of the caller's ticket for seat 2.
    function joinMatch(bytes32 id, uint256 deposit, uint16 elo, uint40 expiresAt, bytes calldata signature)
        external
        nonReentrant
        whenNotPaused
    {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Open);
        address host = m.host;
        if (msg.sender == host) revert CannotJoinOwnMatch(id);
        _checkDeposit(deposit);
        _checkTicket(id, OPPONENT_SEAT, elo, expiresAt, signature);

        uint256 hostDeposit = m.hostDeposit;
        (uint256 hostRisk, uint256 opponentRisk) = Odds.risks(hostDeposit, m.hostElo, deposit, elo);
        uint256 refundableAt = block.timestamp + timeout;
        m.opponent = msg.sender;
        m.opponentElo = elo;
        // Deposits fit in uint64, a risk is never above its deposit, and `timeout` is at most a day.
        // forge-lint: disable-start(unsafe-typecast)
        m.opponentDeposit = uint64(deposit);
        m.hostRisk = uint64(hostRisk);
        m.opponentRisk = uint64(opponentRisk);
        m.refundableAt = uint40(refundableAt);
        // forge-lint: disable-end(unsafe-typecast)
        m.status = Status.Active;
        emit MatchJoined(id, msg.sender, deposit, elo, hostRisk, opponentRisk, refundableAt);

        _credit(id, host, hostDeposit - hostRisk);
        _credit(id, msg.sender, deposit - opponentRisk);
        usdc.safeTransferFrom(msg.sender, address(this), deposit);
    }

    /// @notice Cancels the caller's own match before anyone joins, and returns the deposit. Works while paused.
    /// @param id Match to cancel.
    function cancelMatch(bytes32 id) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Open);
        if (msg.sender != m.host) revert NotPlayer(id, msg.sender);

        uint256 deposit = m.hostDeposit;
        m.status = Status.Cancelled;
        emit MatchCancelled(id, msg.sender, deposit);

        _pay(id, msg.sender, deposit);
    }

    // ------------------------------------------------------------------ Views

    /// @notice Returns a match. Its status is None if the id was never used.
    /// @param id Match to read.
    function getMatch(bytes32 id) external view returns (Match memory) {
        return _matches[id];
    }

    /// @notice Chance that a player beats an opponent, in basis points.
    /// @param elo Player's rating.
    /// @param opponentElo Opponent's rating.
    function winChance(uint16 elo, uint16 opponentElo) external pure returns (uint256) {
        return Odds.winChance(elo, opponentElo);
    }

    /// @notice What each player would risk, calculated exactly as `joinMatch` does it.
    /// @param hostDeposit Host's deposit, in token units.
    /// @param hostElo Host's rating.
    /// @param opponentDeposit Opponent's deposit, in token units.
    /// @param opponentElo Opponent's rating.
    function quote(uint64 hostDeposit, uint16 hostElo, uint64 opponentDeposit, uint16 opponentElo)
        external
        pure
        returns (uint256 hostRisk, uint256 opponentRisk)
    {
        return Odds.risks(hostDeposit, hostElo, opponentDeposit, opponentElo);
    }

    /// @notice Returns the EIP-712 digest the signer must sign to give a player a seat.
    /// @dev The domain includes the chain ID and this contract's address, so signatures work nowhere else.
    /// @param id Match id.
    /// @param player Wallet that may use the ticket.
    /// @param seat `HOST_SEAT` or `OPPONENT_SEAT`.
    /// @param elo Player's rating.
    /// @param expiresAt Last second in which the ticket is valid.
    function hashTicket(bytes32 id, address player, uint8 seat, uint16 elo, uint40 expiresAt)
        public
        view
        returns (bytes32)
    {
        return _hashTypedDataV4(keccak256(abi.encode(TICKET_TYPEHASH, id, player, seat, elo, expiresAt)));
    }

    /// @notice Returns the EIP-712 digest the signer must sign to finish a match.
    /// @param id Match id.
    /// @param winner Winner, or the zero address for a draw.
    function hashResult(bytes32 id, address winner) public view returns (bytes32) {
        return _hashTypedDataV4(keccak256(abi.encode(RESULT_TYPEHASH, id, winner)));
    }

    // ------------------------------------------------------------------ Owner

    /// @notice Replaces the signer. Unused signatures of the old signer stop working at once.
    /// @param newSigner Address of the new signing key.
    function setSigner(address newSigner) external onlyOwner {
        _setSigner(newSigner);
    }

    /// @notice Changes who receives fees, including those of matches already being played.
    /// @param newCollector New fee address.
    function setCollector(address newCollector) external onlyOwner {
        _setCollector(newCollector);
    }

    /// @notice Changes the limits for new deposits, including those that join matches already open.
    /// @param newMinDeposit Smallest deposit, at least `LOWEST_MIN_DEPOSIT`.
    /// @param newMaxDeposit Largest deposit, at least `newMinDeposit`.
    function setDepositBounds(uint256 newMinDeposit, uint256 newMaxDeposit) external onlyOwner {
        _setDepositBounds(newMinDeposit, newMaxDeposit);
    }

    /// @notice Changes the timeout for matches joined from now on.
    /// @param newTimeout Seconds, from `MIN_TIMEOUT` to `MAX_TIMEOUT`.
    function setTimeout(uint256 newTimeout) external onlyOwner {
        _setTimeout(newTimeout);
    }

    /// @notice Blocks creating and joining matches. Players can always settle, cancel, refund and claim.
    function pause() external onlyOwner {
        _pause();
    }

    /// @notice Allows creating and joining matches again.
    function unpause() external onlyOwner {
        _unpause();
    }

    // --------------------------------------------------------------- Internal

    function _requireStatus(bytes32 id, Status current, Status required) private pure {
        if (current != required) revert InvalidStatus(id, current, required);
    }

    function _checkDeposit(uint256 deposit) private view {
        if (deposit < minDeposit || deposit > maxDeposit) revert DepositOutOfBounds(deposit, minDeposit, maxDeposit);
    }

    function _checkTicket(bytes32 id, uint8 seat, uint16 elo, uint40 expiresAt, bytes calldata signature) private view {
        if (block.timestamp > expiresAt) revert TicketExpired(expiresAt);
        _checkSignature(hashTicket(id, msg.sender, seat, elo, expiresAt), signature);
    }

    function _checkSignature(bytes32 digest, bytes calldata signature) private view {
        (address recovered, ECDSA.RecoverError err,) = ECDSA.tryRecover(digest, signature);
        if (err != ECDSA.RecoverError.NoError || recovered != signer) revert InvalidSignature();
    }

    function _credit(bytes32 id, address account, uint256 amount) private {
        if (amount == 0) return;
        balances[account] += amount;
        totalBalance += amount;
        emit BalanceCredited(id, account, amount);
    }

    /// @dev Sends tokens, or adds them to the balance if the token refuses. Call only after updating the status.
    function _pay(bytes32 id, address to, uint256 amount) private {
        if (amount == 0) return;
        if (!usdc.trySafeTransfer(to, amount)) _credit(id, to, amount);
    }

    function _setSigner(address newSigner) private {
        if (newSigner == address(0)) revert InvalidAddress();
        emit SignerUpdated(signer, newSigner);
        signer = newSigner;
    }

    function _setCollector(address newCollector) private {
        // Fees sent to this contract would be lost.
        if (newCollector == address(0) || newCollector == address(this)) revert InvalidAddress();
        emit CollectorUpdated(collector, newCollector);
        collector = newCollector;
    }

    function _setDepositBounds(uint256 newMinDeposit, uint256 newMaxDeposit) private {
        if (newMinDeposit < LOWEST_MIN_DEPOSIT || newMinDeposit > newMaxDeposit || newMaxDeposit > type(uint64).max) {
            revert InvalidDepositBounds();
        }
        minDeposit = newMinDeposit;
        maxDeposit = newMaxDeposit;
        emit DepositBoundsUpdated(newMinDeposit, newMaxDeposit);
    }

    function _setTimeout(uint256 newTimeout) private {
        if (newTimeout < MIN_TIMEOUT || newTimeout > MAX_TIMEOUT) revert InvalidTimeout();
        timeout = newTimeout;
        emit TimeoutUpdated(newTimeout);
    }
}
````

- [ ] **Step 5: Run the tests**

Run: `forge test && forge fmt --check src/PotEscrow.sol test/PotEscrowBase.sol test/PotEscrow.t.sol && forge lint`
Expected: everything passes, including 23 tests in `PotEscrowTest` and the old `MatchEscrow` tests. No lint warnings.

- [ ] **Step 6: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add contracts/src/PotEscrow.sol contracts/test/PotEscrowBase.sol contracts/test/PotEscrow.t.sol
git commit -m "feat: add a pot escrow with signed tickets and unequal deposits" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

### Task 3: Results, refunds and claims

**Files:**
- Modify: `src/PotEscrow.sol` (insert before the `Views` section)
- Test: `test/PotEscrowPayout.t.sol`

**Interfaces:**
- Consumes: the private helpers and `PotEscrowBase` from task 2.
- Produces: `settle(bytes32 id, address winner, bytes signature)`, `refundExpired(bytes32 id)`, `claim()`.

- [ ] **Step 1: Write the failing tests.** Create `test/PotEscrowPayout.t.sol`:

````solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {MockUSDC} from "./mocks/MockUSDC.sol";
import {PotEscrow} from "../src/PotEscrow.sol";
import {PotEscrowBase} from "./PotEscrowBase.sol";

/// @notice Results, refunds, balances and claims.
contract PotEscrowPayoutTest is PotEscrowBase {
    // -------------------------------------------------------------- Results

    function test_StrongerHostWins() public {
        _start(ID);
        bytes memory result = _result(ID, alice);
        vm.expectEmit(address(escrow));
        emit PotEscrow.MatchSettled(ID, alice, 1_950_599, 39_808);
        vm.expectEmit(address(escrow));
        emit PotEscrow.BalanceCredited(ID, alice, 11_950_599);
        vm.prank(mallory); // Anyone can submit it.
        escrow.settle(ID, alice, result);

        _assertStatus(ID, PotEscrow.Status.Settled);
        assertEq(usdc.balanceOf(collector), 39_808);
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(alice), START_BALANCE + 1_950_599);
        assertEq(usdc.balanceOf(bob), START_BALANCE - BOB_RISK);
        assertEq(usdc.balanceOf(address(escrow)), 0);
        assertEq(escrow.totalBalance(), 0);
    }

    function test_WeakerOpponentWins() public {
        _start(ID);
        escrow.settle(ID, bob, _result(ID, bob));

        assertEq(usdc.balanceOf(collector), 200_000);
        assertEq(escrow.balances(alice), 0);
        _claim(bob);
        assertEq(usdc.balanceOf(bob), START_BALANCE + 9_800_000);
        assertEq(usdc.balanceOf(alice), START_BALANCE - DEPOSIT);
        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    function test_DrawReturnsBothRisksWithoutFee() public {
        _start(ID);
        bytes memory result = _result(ID, address(0));
        vm.expectEmit(address(escrow));
        emit PotEscrow.MatchSettled(ID, address(0), 0, 0);
        escrow.settle(ID, address(0), result);

        assertEq(usdc.balanceOf(collector), 0);
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(alice), START_BALANCE);
        assertEq(usdc.balanceOf(bob), START_BALANCE);
    }

    function test_RevertWhen_WinnerIsNotAPlayer() public {
        _start(ID);
        bytes memory result = _result(ID, mallory);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.InvalidWinner.selector, ID, mallory));
        escrow.settle(ID, mallory, result);
    }

    function test_RevertWhen_ResultSignatureIsInvalid() public {
        _start(ID);
        (, uint256 otherKey) = makeAddrAndKey("other signer");
        bytes32 digest = escrow.hashResult(ID, bob);
        _expectSettleRevert(bob, _signDigest(otherKey, digest));
        _expectSettleRevert(bob, "");
        _expectSettleRevert(bob, new bytes(65));
        _expectSettleRevert(bob, _result(ID, alice)); // another winner
        _expectSettleRevert(bob, _result(keccak256("other"), bob)); // another match

        // The other valid form of the same signature is refused too.
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(signerKey, digest);
        uint256 order = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141;
        _expectSettleRevert(bob, abi.encodePacked(r, bytes32(order - uint256(s)), v == 27 ? uint8(28) : uint8(27)));
    }

    function test_RevertWhen_ATicketIsUsedAsAResult() public {
        _start(ID);
        _expectSettleRevert(bob, _ticket(ID, bob, OPPONENT_SEAT, BOB_ELO));
    }

    function test_RevertWhen_ResultIsReplayedOnAnotherChain() public {
        _start(ID);
        bytes memory result = _result(ID, bob);
        vm.chainId(8453);
        _expectSettleRevert(bob, result);
    }

    function test_RevertWhen_SettlingInWrongStatus() public {
        bytes memory result = _result(ID, alice);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.None, PotEscrow.Status.Active));
        escrow.settle(ID, alice, result);
        _create(ID, DEPOSIT);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Open, PotEscrow.Status.Active));
        escrow.settle(ID, alice, result);
        _join(ID, DEPOSIT);
        escrow.settle(ID, alice, result);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Settled, PotEscrow.Status.Active));
        escrow.settle(ID, alice, result);
    }

    function test_ReplacingTheSignerInvalidatesOldResults() public {
        _start(ID);
        bytes memory oldResult = _result(ID, bob);
        (address newSigner, uint256 newKey) = makeAddrAndKey("new signer");
        vm.prank(owner);
        escrow.setSigner(newSigner);
        _expectSettleRevert(bob, oldResult);
        signerKey = newKey;
        escrow.settle(ID, bob, _result(ID, bob));
    }

    // -------------------------------------------------------------- Refunds

    function test_EitherPlayerCanTakeTheRefund() public {
        address[2] memory callers = [alice, bob];
        for (uint256 i = 0; i < callers.length; i++) {
            bytes32 id = keccak256(abi.encode("refund", i));
            _start(id);
            skip(1 hours);
            vm.expectEmit(address(escrow));
            emit PotEscrow.MatchExpired(id, callers[i]);
            vm.prank(callers[i]);
            escrow.refundExpired(id);
            _assertStatus(id, PotEscrow.Status.Cancelled);
        }
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(alice), START_BALANCE);
        assertEq(usdc.balanceOf(bob), START_BALANCE);
        assertEq(usdc.balanceOf(collector), 0);
    }

    function test_LateResultCountsUntilTheRefund() public {
        _start(ID);
        skip(2 hours);
        escrow.settle(ID, bob, _result(ID, bob));
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Settled, PotEscrow.Status.Active));
        vm.prank(alice);
        escrow.refundExpired(ID);

        bytes32 refunded = keccak256("refunded");
        _start(refunded);
        skip(1 hours);
        vm.prank(alice);
        escrow.refundExpired(refunded);
        bytes memory result = _result(refunded, bob);
        vm.expectRevert(_wrongStatus(refunded, PotEscrow.Status.Cancelled, PotEscrow.Status.Active));
        escrow.settle(refunded, bob, result);
    }

    function test_RevertWhen_RefundIsNotAllowed() public {
        _create(ID, DEPOSIT);
        vm.expectRevert(_wrongStatus(ID, PotEscrow.Status.Open, PotEscrow.Status.Active));
        vm.prank(alice);
        escrow.refundExpired(ID);

        _join(ID, DEPOSIT);
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        vm.warp(deadline - 1);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NotExpired.selector, ID, deadline));
        vm.prank(alice);
        escrow.refundExpired(ID);
        vm.warp(deadline);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NotPlayer.selector, ID, mallory));
        vm.prank(mallory);
        escrow.refundExpired(ID);
    }

    function test_TimeoutChangeDoesNotAffectJoinedMatches() public {
        _start(ID);
        vm.prank(owner);
        escrow.setTimeout(15 minutes);
        uint256 deadline = vm.getBlockTimestamp() + 1 hours;
        skip(30 minutes);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NotExpired.selector, ID, deadline));
        vm.prank(alice);
        escrow.refundExpired(ID);
    }

    // ------------------------------------------------------ Balances, claims

    function test_UnriskedPartCanBeClaimedDuringTheMatch() public {
        _start(ID);
        vm.expectEmit(address(escrow));
        emit PotEscrow.Claimed(bob, DEPOSIT - BOB_RISK);
        vm.prank(bob);
        escrow.claim();
        assertEq(usdc.balanceOf(bob), START_BALANCE - BOB_RISK);
        assertEq(usdc.balanceOf(address(escrow)), ALICE_RISK + BOB_RISK);

        escrow.settle(ID, bob, _result(ID, bob));
        assertEq(escrow.balances(bob), BOB_RISK + 9_800_000);
    }

    function test_OneClaimCollectsSeveralMatches() public {
        bytes32 other = keccak256("match 2");
        _start(ID);
        _start(other);
        escrow.settle(ID, bob, _result(ID, bob));
        escrow.settle(other, address(0), _result(other, address(0)));
        assertEq(escrow.balances(bob), DEPOSIT + 9_800_000 + DEPOSIT);
        _claim(bob);
        assertEq(usdc.balanceOf(bob), START_BALANCE + 9_800_000);
    }

    function test_RevertWhen_NothingToClaim() public {
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NothingToClaim.selector, mallory));
        vm.prank(mallory);
        escrow.claim();

        _start(ID);
        _claim(bob);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.NothingToClaim.selector, bob));
        vm.prank(bob);
        escrow.claim();
    }

    function test_BlockedPlayerDoesNotLockTheOther() public {
        _start(ID);
        usdc.setBlocked(alice, true);
        escrow.settle(ID, alice, _result(ID, alice));
        _claim(bob);

        vm.expectRevert(abi.encodeWithSelector(MockUSDC.Blocked.selector, alice));
        vm.prank(alice);
        escrow.claim();
        assertEq(escrow.balances(alice), 11_950_599, "the balance is kept");
        usdc.setBlocked(alice, false);
        _claim(alice);
        assertEq(usdc.balanceOf(alice), START_BALANCE + 1_950_599);
    }

    function test_BlockedCollectorCollectsTheFeeLater() public {
        _start(ID);
        usdc.setBlocked(collector, true);
        escrow.settle(ID, bob, _result(ID, bob));
        assertEq(escrow.balances(collector), 200_000);
        usdc.setBlocked(collector, false);
        _claim(collector);
        assertEq(usdc.balanceOf(collector), 200_000);
    }

    function test_BlockedHostCanStillCancel() public {
        _create(ID, DEPOSIT);
        usdc.setBlocked(alice, true);
        vm.prank(alice);
        escrow.cancelMatch(ID);
        _assertStatus(ID, PotEscrow.Status.Cancelled);
        usdc.setBlocked(alice, false);
        _claim(alice);
        assertEq(usdc.balanceOf(alice), START_BALANCE);
    }

    function test_LowGasCannotKeepTheFeeFromBeingPaid() public {
        _start(ID);
        bytes memory call = abi.encodeCall(PotEscrow.settle, (ID, bob, _result(ID, bob)));
        uint256 snapshot = vm.snapshotState();
        for (uint256 gasLimit = 30_000; gasLimit <= 250_000; gasLimit += 500) {
            (bool ok,) = address(escrow).call{gas: gasLimit}(call);
            if (ok) assertEq(usdc.balanceOf(collector), 200_000, "the fee was not paid out");
            vm.revertToState(snapshot);
        }
        (bool success,) = address(escrow).call{gas: 250_000}(call);
        assertTrue(success, "the highest limit should be enough");
    }

    function test_PlayersCanGetOutWhilePaused() public {
        bytes32 open = keccak256("open");
        bytes32 expiring = keccak256("expiring");
        _start(ID);
        _start(expiring);
        _create(open, DEPOSIT);
        vm.prank(owner);
        escrow.pause();

        escrow.settle(ID, bob, _result(ID, bob));
        vm.prank(alice);
        escrow.cancelMatch(open);
        skip(1 hours);
        vm.prank(alice);
        escrow.refundExpired(expiring);
        _claim(alice);
        _claim(bob);
        assertEq(usdc.balanceOf(address(escrow)), 0);
    }

    function test_ReentrancyIsBlocked() public {
        _start(ID);
        bytes32 other = keccak256("match 2");
        _start(other);
        usdc.setHook(address(escrow), abi.encodeCall(PotEscrow.settle, (other, bob, _result(other, bob))));
        _claim(bob);

        assertFalse(usdc.hookSucceeded());
        assertEq(bytes4(usdc.hookResult()), ReentrancyGuard.ReentrancyGuardReentrantCall.selector);
        _assertStatus(other, PotEscrow.Status.Active);
    }

    // ----------------------------------------------------------------- Fuzz

    function testFuzz_NothingIsLostOrCreated(
        uint256 depositA,
        uint16 eloA,
        uint256 depositB,
        uint16 eloB,
        uint8 outcome
    ) public {
        depositA = bound(depositA, 1e6, 100e6);
        depositB = bound(depositB, 1e6, 100e6);
        address winner = [alice, bob, address(0)][outcome % 3];
        bytes memory ticket = _ticket(ID, alice, HOST_SEAT, eloA);
        vm.prank(alice);
        escrow.createMatch(ID, depositA, eloA, _expiry(), ticket);
        ticket = _ticket(ID, bob, OPPONENT_SEAT, eloB);
        vm.prank(bob);
        escrow.joinMatch(ID, depositB, eloB, _expiry(), ticket);
        PotEscrow.Match memory m = escrow.getMatch(ID);
        escrow.settle(ID, winner, _result(ID, winner));

        uint256 fee = usdc.balanceOf(collector);
        uint256 balanceA = escrow.balances(alice);
        uint256 balanceB = escrow.balances(bob);
        assertEq(balanceA + balanceB + fee, depositA + depositB);
        assertEq(usdc.balanceOf(address(escrow)), balanceA + balanceB);
        if (winner == alice) {
            assertGe(balanceA, depositA, "a winner lost money");
            assertEq(balanceB, depositB - m.opponentRisk);
            assertEq(fee, uint256(m.opponentRisk) * 2 / 100);
        } else if (winner == bob) {
            assertGe(balanceB, depositB, "a winner lost money");
            assertEq(balanceA, depositA - m.hostRisk);
            assertEq(fee, uint256(m.hostRisk) * 2 / 100);
        } else {
            assertEq(balanceA, depositA);
            assertEq(balanceB, depositB);
        }
    }

    function testFuzz_OutsiderNeverWins(address winner) public {
        vm.assume(winner != alice && winner != bob && winner != address(0));
        _start(ID);
        bytes memory result = _result(ID, winner);
        vm.expectRevert(abi.encodeWithSelector(PotEscrow.InvalidWinner.selector, ID, winner));
        escrow.settle(ID, winner, result);
    }

    // -------------------------------------------------------------- Helpers

    function _claim(address account) private {
        if (escrow.balances(account) == 0) return;
        vm.prank(account);
        escrow.claim();
    }

    function _expectSettleRevert(address winner, bytes memory signature) private {
        vm.expectRevert(PotEscrow.InvalidSignature.selector);
        escrow.settle(ID, winner, signature);
    }
}
````

- [ ] **Step 2: Run them and see them fail**

Run: `forge test --match-contract PotEscrowPayoutTest`
Expected: compilation fails because `settle`, `refundExpired` and `claim` do not exist.

- [ ] **Step 3: Add the three functions.** In `src/PotEscrow.sol`, insert this directly before the line `    // ------------------------------------------------------------------ Views`, after `cancelMatch`:

````solidity
    /// @notice Finishes an Active match with a signed result. Anyone can call it, even while paused.
    /// @dev Still works after the refund deadline, until a player takes the refund.
    /// @param id Match to settle.
    /// @param winner The host, the opponent, or the zero address for a draw, which returns both risks without a fee.
    /// @param signature EIP-712 signature of `Result(id, winner)` by `signer`.
    function settle(bytes32 id, address winner, bytes calldata signature) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Active);

        address host = m.host;
        address opponent = m.opponent;
        // Checked besides the signature, so a stolen signer key cannot pay an outside address.
        if (winner != address(0) && winner != host && winner != opponent) revert InvalidWinner(id, winner);
        _checkSignature(hashResult(id, winner), signature);

        uint256 hostRisk = m.hostRisk;
        uint256 opponentRisk = m.opponentRisk;
        m.status = Status.Settled;

        if (winner == address(0)) {
            emit MatchSettled(id, address(0), 0, 0);
            _credit(id, host, hostRisk);
            _credit(id, opponent, opponentRisk);
        } else {
            (uint256 winnerRisk, uint256 loserRisk) =
                winner == host ? (hostRisk, opponentRisk) : (opponentRisk, hostRisk);
            uint256 fee = loserRisk * FEE_BPS / Odds.BPS;
            uint256 prize = loserRisk - fee;
            emit MatchSettled(id, winner, prize, fee);
            _credit(id, winner, winnerRisk + prize);
            _pay(id, collector, fee);
        }
    }

    /// @notice Returns both risks of an Active match that was not settled in time. Works while paused.
    /// @param id Match to refund. The caller must be one of its players.
    function refundExpired(bytes32 id) external nonReentrant {
        Match storage m = _matches[id];
        _requireStatus(id, m.status, Status.Active);

        address host = m.host;
        address opponent = m.opponent;
        if (msg.sender != host && msg.sender != opponent) revert NotPlayer(id, msg.sender);
        if (block.timestamp < m.refundableAt) revert NotExpired(id, m.refundableAt);

        m.status = Status.Cancelled;
        emit MatchExpired(id, msg.sender);

        _credit(id, host, m.hostRisk);
        _credit(id, opponent, m.opponentRisk);
    }

    /// @notice Sends the caller their whole balance. Works while paused.
    /// @dev Reverts while the token refuses to pay the caller, which keeps the balance.
    function claim() external nonReentrant {
        uint256 amount = balances[msg.sender];
        if (amount == 0) revert NothingToClaim(msg.sender);

        balances[msg.sender] = 0;
        totalBalance -= amount;
        emit Claimed(msg.sender, amount);

        usdc.safeTransfer(msg.sender, amount);
    }
````

Keep one empty line between `claim` and the `Views` line.

- [ ] **Step 4: Run the tests**

Run: `forge test && forge fmt --check src/PotEscrow.sol test/PotEscrowPayout.t.sol && forge lint`
Expected: everything passes, including 24 tests in `PotEscrowPayoutTest`. No lint warnings.

- [ ] **Step 5: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add contracts/src/PotEscrow.sol contracts/test/PotEscrowPayout.t.sol
git commit -m "feat: settle pots into balances that players claim" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

### Task 4: Invariants

**Files:**
- Test: `test/PotEscrow.invariant.t.sol`

**Interfaces:**
- Consumes: the whole public interface of `PotEscrow`, and `PotEscrowBase`.
- Produces: nothing for later tasks.

- [ ] **Step 1: Create `test/PotEscrow.invariant.t.sol`:**

````solidity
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
````

- [ ] **Step 2: Run it**

Run: `forge test --match-contract PotEscrowInvariantTest -vv`
Expected: 3 invariants pass with 256 runs, 25600 calls and 0 reverts. The log lines show counts above 0 for most actions in the last run.

- [ ] **Step 3: Prove that it can fail.** In `src/PotEscrow.sol`, temporarily delete the line `        totalBalance -= amount;` in `claim`, and run the command from step 2 again.
Expected: `invariant_HoldsExactlyWhatItOwes` or `invariant_TotalBalanceMatchesAccounts` fails. Put the line back, check that `git diff src` is empty, and run it once more: it passes.

- [ ] **Step 4: Check formatting and lints**

Run: `forge fmt --check test/PotEscrow.invariant.t.sol && forge lint`
Expected: no changes and no warnings.

- [ ] **Step 5: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add contracts/test/PotEscrow.invariant.t.sol
git commit -m "test: check that the pot escrow always holds what it owes" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

### Task 5: Signing tickets and results

**Files:**
- Create: `ts/signatures.ts`
- Modify: `package.json` (the `test:ts` script)
- Delete: `ts/signResult.ts`, `ts/signResult.test.ts`
- Test: `ts/signatures.test.ts`

**Interfaces:**
- Consumes: the compiled `PotEscrow` and `MockUSDC` in `out/`.
- Produces, for the signing service in part 3: `signTicket(account, escrow, chainId, ticket)`, `signResult(account, escrow, chainId, result)`, `ticketTypedData`, `resultTypedData`, `HOST_SEAT`, `OPPONENT_SEAT`, and the types `Ticket` and `MatchResult`.

- [ ] **Step 1: Write the failing test.** Create `ts/signatures.test.ts`:

````typescript
// Proves that PotEscrow accepts signatures from signatures.ts, and recalculates its odds, on a throwaway local chain.
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { readFileSync } from "node:fs";
import { createServer, type AddressInfo } from "node:net";
import { after, before, describe, it } from "node:test";
import {
    createPublicClient, createTestClient, createWalletClient, hashTypedData, http, keccak256, maxUint256, parseEther,
    parseEventLogs, toHex, zeroAddress, type Abi, type Address, type Hex, type PrivateKeyAccount,
} from "viem";
import { generatePrivateKey, privateKeyToAccount } from "viem/accounts";
import { foundry } from "viem/chains";
import { HOST_SEAT, OPPONENT_SEAT, resultTypedData, signResult, signTicket, ticketTypedData, type Ticket } from "./signatures.js";

const DEPOSIT = 10_000_000n;

function artifact(file: string, name: string): { abi: Abi, bytecode: Hex }
{
    const { abi, bytecode } = JSON.parse(readFileSync(new URL(`../out/${file}/${name}.json`, import.meta.url), "utf8"));
    return { abi, bytecode: bytecode.object };
}
const USDC = artifact("MockUSDC.sol", "MockUSDC");
const ESCROW = artifact("PotEscrow.sol", "PotEscrow");

function free_port(): Promise<number>
{
    return new Promise((resolve, reject) =>
    {
        const server = createServer().on("error", reject).listen(0, "127.0.0.1", () =>
        {
            const { port } = server.address() as AddressInfo;
            server.close(() => resolve(port));
        });
    });
}

describe("signatures", () =>
{
    // New keys on every run, so no key is ever stored.
    const [deployer, signer, alice, bob, fees] = Array.from({ length: 5 }, () => privateKeyToAccount(generatePrivateKey()));
    let anvil: ChildProcess;
    let transport: ReturnType<typeof http>;
    let client: ReturnType<typeof make_client>;
    let usdc: Address;
    let escrow: Address;
    let chain_id: number;

    const make_client = () => createPublicClient({ chain: foundry, transport, pollingInterval: 50 });
    const wallet = (account: PrivateKeyAccount) => createWalletClient({ account, chain: foundry, transport });

    async function deploy({ abi, bytecode }: { abi: Abi, bytecode: Hex }, args: unknown[]): Promise<Address>
    {
        const hash = await wallet(deployer).deployContract({ abi, bytecode, args });
        const receipt = await client.waitForTransactionReceipt({ hash });
        assert.equal(receipt.status, "success");
        return receipt.contractAddress!;
    }

    async function send(account: PrivateKeyAccount, address: Address, abi: Abi, functionName: string, args: unknown[])
    {
        const { request } = await client.simulateContract({ account, address, abi, functionName, args });
        return client.waitForTransactionReceipt({ hash: await wallet(account).writeContract(request) });
    }

    const balance = (address: Address) =>
        client.readContract({ address: usdc, abi: USDC.abi, functionName: "balanceOf", args: [address] }) as Promise<bigint>;

    const claimable = (address: Address) =>
        client.readContract({ address: escrow, abi: ESCROW.abi, functionName: "balances", args: [address] }) as Promise<bigint>;

    /** The arguments of `createMatch` and `joinMatch`, with a ticket that is valid for 5 minutes of chain time. */
    async function seat_args(player: Address, id: Hex, seat: Ticket["seat"], elo: number, deposit = DEPOSIT)
    {
        const expiresAt = Number((await client.getBlock()).timestamp) + 300;
        const signature = await signTicket(signer, escrow, chain_id, { id, player, seat, elo, expiresAt });
        return [id, deposit, elo, expiresAt, signature];
    }

    /** Alice is rated 100 above Bob, as in the example in the README. */
    async function start_match(name: string): Promise<Hex>
    {
        const id = keccak256(toHex(name));
        await send(alice, escrow, ESCROW.abi, "createMatch", await seat_args(alice.address, id, HOST_SEAT, 1_100));
        await send(bob, escrow, ESCROW.abi, "joinMatch", await seat_args(bob.address, id, OPPONENT_SEAT, 1_000));
        return id;
    }

    before(async () =>
    {
        const port = await free_port();
        anvil = spawn("anvil", ["--host", "127.0.0.1", "--port", String(port), "--silent"], { stdio: "ignore" });
        const failed = new Promise<never>((_, reject) => anvil.once("error", reject));
        transport = http(`http://127.0.0.1:${port}`, { retryCount: 0 });
        client = make_client();

        const ready = async () =>
        {
            for (let i = 0; i < 100; i++)
            {
                try { return await client.getChainId(); }
                catch { await new Promise(resolve => setTimeout(resolve, 100)); }
            }
            throw new Error("anvil did not start");
        };
        chain_id = await Promise.race([ready(), failed]);

        const test = createTestClient({ chain: foundry, mode: "anvil", transport });
        for (const { address } of [deployer, alice, bob]) await test.setBalance({ address, value: parseEther("10") });

        usdc = await deploy(USDC, []);
        escrow = await deploy(ESCROW, [usdc, deployer.address, signer.address, fees.address]);
        for (const player of [alice, bob])
        {
            await send(deployer, usdc, USDC.abi, "mint", [player.address, 10n * DEPOSIT]);
            await send(player, usdc, USDC.abi, "approve", [escrow, maxUint256]);
        }
    });

    after(() => { anvil?.kill(); });

    it("hashes the same typed data as the contract", async () =>
    {
        const id = keccak256(toHex("hash"));
        const hash_of = (functionName: string, args: unknown[]) =>
            client.readContract({ address: escrow, abi: ESCROW.abi, functionName, args });

        for (const winner of [alice.address, null])
        {
            const data = resultTypedData(escrow, chain_id, { id, winner });
            assert.equal(hashTypedData(data), await hash_of("hashResult", [id, data.message.winner]));
        }
        const ticket: Ticket = { id, player: alice.address, seat: HOST_SEAT, elo: 1_234, expiresAt: 1_800_000_000 };
        assert.equal(hashTypedData(ticketTypedData(escrow, chain_id, ticket)),
            await hash_of("hashTicket", [id, alice.address, HOST_SEAT, 1_234, 1_800_000_000]));
    });

    it("pays a win into the balances, and both players claim", async () =>
    {
        const before = { alice: await balance(alice.address), bob: await balance(bob.address) };
        const id = await start_match("win");
        assert.equal(await claimable(bob.address), 8_009_593n);
        const signature = await signResult(signer, escrow, chain_id, { id, winner: alice.address });
        const receipt = await send(bob, escrow, ESCROW.abi, "settle", [id, alice.address, signature]);
        const events = parseEventLogs({ abi: ESCROW.abi, logs: receipt.logs }) as unknown as { eventName: string }[];
        assert.ok(events.some(event => event.eventName === "MatchSettled"));

        await send(alice, escrow, ESCROW.abi, "claim", []);
        await send(bob, escrow, ESCROW.abi, "claim", []);
        assert.equal(await balance(alice.address) - before.alice, 1_950_599n);
        assert.equal(await balance(bob.address) - before.bob, -1_990_407n);
        assert.equal(await balance(fees.address), 39_808n);
        assert.equal(await balance(escrow), 0n);
    });

    it("settles a draw", async () =>
    {
        const before = await balance(alice.address);
        const id = await start_match("draw");
        const signature = await signResult(signer, escrow, chain_id, { id, winner: null });
        await send(bob, escrow, ESCROW.abi, "settle", [id, zeroAddress, signature]);
        await send(alice, escrow, ESCROW.abi, "claim", []);
        assert.equal(await balance(alice.address), before);
    });

    it("is rejected for another chain, contract or signer", async () =>
    {
        const id = await start_match("rejected");
        const result = { id, winner: bob.address };
        const signatures = [
            await signResult(signer, escrow, 8453, result),
            await signResult(signer, usdc, chain_id, result),
            await signResult(alice, escrow, chain_id, result),
        ];
        for (const signature of signatures)
            await assert.rejects(send(alice, escrow, ESCROW.abi, "settle", [id, bob.address, signature]), /InvalidSignature/);
    });

    it("uses the odds of a first-to-6 match, capped at 90%", async () =>
    {
        /** Chance in basis points to win 6 rounds before the opponent does, `gap` rating points above them. */
        const match_chance = (gap: number) =>
        {
            const round = 1 / (1 + 10 ** (-gap / 400));
            let chance = 0;
            let combinations = 1; // Ways to arrange the rounds lost before the last win: C(5 + lost, lost).
            for (let lost = 0; lost < 6; lost++)
            {
                chance += combinations * round ** 6 * (1 - round) ** lost;
                combinations = combinations * (6 + lost) / (lost + 1);
            }
            return chance * 10_000;
        };

        const gaps = Array.from({ length: 201 }, (_, gap) => gap);
        const chances = await Promise.all(gaps.map(gap =>
            client.readContract({ address: escrow, abi: ESCROW.abi, functionName: "winChance", args: [1_000 + gap, 1_000] })));
        for (const gap of gaps)
        {
            const expected = Math.min(9_000, match_chance(gap));
            const chance = Number(chances[gap]);
            if (gap % 10 === 0) assert.equal(chance, Math.round(expected), `gap ${gap}`);
            else assert.ok(Math.abs(chance - expected) < 5, `gap ${gap}: ${chance} is not close to ${expected}`);
        }
    });
});
````

- [ ] **Step 2: Point the test script at it, and delete the old files.** In `package.json`, replace `ts/signResult.test.ts` with `ts/signatures.test.ts` in the `test:ts` script. Then run `git rm ts/signResult.ts ts/signResult.test.ts`.

- [ ] **Step 3: Run it and see it fail**

Run: `npm run test:ts`
Expected: `tsc` fails because `./signatures.js` cannot be found.

- [ ] **Step 4: Create `ts/signatures.ts`:**

````typescript
// How the signing service signs tickets and results for PotEscrow.
import { zeroAddress, type Address, type Hex, type LocalAccount } from "viem";

/** Must match TICKET_TYPEHASH in src/PotEscrow.sol. */
export const TICKET_TYPES = {
    Ticket: [
        { name: "id", type: "bytes32" },
        { name: "player", type: "address" },
        { name: "seat", type: "uint8" },
        { name: "elo", type: "uint16" },
        { name: "expiresAt", type: "uint40" },
    ],
} as const;

/** Must match RESULT_TYPEHASH in src/PotEscrow.sol. */
export const RESULT_TYPES = {
    Result: [
        { name: "id", type: "bytes32" },
        { name: "winner", type: "address" },
    ],
} as const;

export const HOST_SEAT = 1;
export const OPPONENT_SEAT = 2;

export interface Ticket
{
    /** The on-chain match id. */
    id: Hex;
    /** The only wallet that can use the ticket. */
    player: Address;
    seat: typeof HOST_SEAT | typeof OPPONENT_SEAT;
    /** The player's rating as a whole number from 0 to 65535. */
    elo: number;
    /** Unix time in seconds. The ticket still works in this second. */
    expiresAt: number;
}

export interface MatchResult
{
    /** The on-chain match id. */
    id: Hex;
    /** The winner's wallet, or null for a draw or an aborted game. */
    winner: Address | null;
}

/** The chain ID and address stop a signature from working anywhere else. */
const domain = (escrow: Address, chainId: number) =>
    ({ name: "PotEscrow", version: "1", chainId, verifyingContract: escrow }) as const;

/** The exact ticket data the contract hashes. */
export function ticketTypedData(escrow: Address, chainId: number, ticket: Ticket)
{
    const { id, player, seat, elo, expiresAt } = ticket;
    return {
        domain: domain(escrow, chainId),
        types: TICKET_TYPES,
        primaryType: "Ticket",
        message: { id, player, seat, elo, expiresAt },
    } as const;
}

/** The exact result data the contract hashes. */
export function resultTypedData(escrow: Address, chainId: number, { id, winner }: MatchResult)
{
    return {
        domain: domain(escrow, chainId),
        types: RESULT_TYPES,
        primaryType: "Result",
        message: { id, winner: winner ?? zeroAddress },
    } as const;
}

/**
 * Lets one wallet take one seat with one rating. The player passes it to `createMatch` or `joinMatch`.
 * Load the account from a secret store or an environment variable, never from code.
 */
export function signTicket(account: LocalAccount, escrow: Address, chainId: number, ticket: Ticket): Promise<Hex>
{
    return account.signTypedData(ticketTypedData(escrow, chainId, ticket));
}

/**
 * Signs a result. Anyone can then submit it with `settle(id, winner, signature)`.
 * Sign only one result per match: whichever is submitted first counts.
 */
export function signResult(account: LocalAccount, escrow: Address, chainId: number, result: MatchResult): Promise<Hex>
{
    return account.signTypedData(resultTypedData(escrow, chainId, result));
}
````

- [ ] **Step 5: Run the test**

Run: `npm run test:ts`
Expected: 5 tests pass. The last one recalculates the odds table without using the contract's numbers.

- [ ] **Step 6: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add contracts/ts contracts/package.json
git commit -m "feat: sign pot tickets and results with viem" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

### Task 6: Deployment script, guide, and removal of `MatchEscrow`

**Files:**
- Modify: `script/Deploy.s.sol`, `test/Deploy.t.sol`, `.env.example`, `README.md` (replace each file completely)
- Delete: `src/MatchEscrow.sol`, `test/MatchEscrow.t.sol`, `test/MatchEscrow.invariant.t.sol`, `test/MatchEscrowBase.sol`

**Interfaces:**
- Consumes: the constructor `PotEscrow(address usdc_, address owner_, address signer_, address collector_)`.
- Produces: `forge script script/Deploy.s.sol`, which reads `USDC_ADDRESS`, `OWNER_ADDRESS`, `SIGNER_ADDRESS`, `COLLECTOR_ADDRESS` and `DEPLOYER_PRIVATE_KEY`.

- [ ] **Step 1: Write the failing test.** Replace `test/Deploy.t.sol`:

````solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Deploy} from "../script/Deploy.s.sol";
import {PotEscrow} from "../src/PotEscrow.sol";
import {PotEscrowBase} from "./PotEscrowBase.sol";

contract DeployTest is PotEscrowBase {
    function test_DeployScriptUsesTheEnvironment() public {
        (address deployer, uint256 deployerKey) = makeAddrAndKey("deployer");
        vm.setEnv("USDC_ADDRESS", vm.toString(address(usdc)));
        vm.setEnv("OWNER_ADDRESS", vm.toString(owner));
        vm.setEnv("SIGNER_ADDRESS", vm.toString(signer));
        vm.setEnv("COLLECTOR_ADDRESS", vm.toString(collector));
        vm.setEnv("DEPLOYER_PRIVATE_KEY", vm.toString(bytes32(deployerKey)));

        PotEscrow deployed = new Deploy().run();

        assertEq(address(deployed.usdc()), address(usdc));
        assertEq(deployed.owner(), owner);
        assertEq(deployed.signer(), signer);
        assertEq(deployed.collector(), collector);
        assertEq(deployed.FEE_BPS(), 200);
        assertEq(deployed.minDeposit(), 1e6);
        assertEq(deployed.maxDeposit(), 100e6);
        assertEq(deployed.timeout(), 1 hours);
        assertTrue(deployed.owner() != deployer);
    }
}
````

- [ ] **Step 2: Run it and see it fail**

Run: `forge test --match-contract DeployTest`
Expected: compilation fails, because the script still returns a `MatchEscrow`.

- [ ] **Step 3: Replace `script/Deploy.s.sol`:**

````solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Script, console} from "forge-std/Script.sol";
import {PotEscrow} from "../src/PotEscrow.sol";

/// @notice Deploys PotEscrow with settings from the environment. Broadcasts only when forge is run with `--broadcast`.
contract Deploy is Script {
    function run() external returns (PotEscrow escrow) {
        address usdc = vm.envAddress("USDC_ADDRESS");
        address owner = vm.envAddress("OWNER_ADDRESS");
        address signer = vm.envAddress("SIGNER_ADDRESS");
        address collector = vm.envAddress("COLLECTOR_ADDRESS");

        console.log("Chain ID:     ", block.chainid);
        console.log("USDC:         ", usdc);
        console.log("Owner:        ", owner);
        console.log("Signer:       ", signer);
        console.log("Collector:    ", collector);

        vm.startBroadcast(vm.envUint("DEPLOYER_PRIVATE_KEY"));
        escrow = new PotEscrow(usdc, owner, signer, collector);
        vm.stopBroadcast();

        console.log("PotEscrow:    ", address(escrow));
    }
}
````

- [ ] **Step 4: Replace `.env.example`:**

````sh
# Copy to .env and fill in. Never commit .env.
BASE_SEPOLIA_RPC_URL=https://sepolia.base.org

# USDC token on the target network. Check it against Circle's published list.
USDC_ADDRESS=0xYourUsdcTokenAddress

# Can pause new matches and change settings. Use a multisig on mainnet.
OWNER_ADDRESS=0xYourOwnerAddress

# Address (not key) of the wallet that signs tickets and results.
SIGNER_ADDRESS=0xYourSignerAddress

# Receives the 2% fee on winnings.
COLLECTOR_ADDRESS=0xYourCollectorAddress

# Pays gas for the deployment and gets no rights over the contract. Use a throwaway testnet wallet.
DEPLOYER_PRIVATE_KEY=0xYourDeployerPrivateKey
````

- [ ] **Step 5: Delete the old contract and its tests**

````sh
git rm src/MatchEscrow.sol test/MatchEscrow.t.sol test/MatchEscrow.invariant.t.sol test/MatchEscrowBase.sol
````

- [ ] **Step 6: Replace `README.md`:**

````markdown
# Tankwager pot escrow

`PotEscrow` holds the USDC of 1v1 matches played off-chain. Each player deposits any amount, and the contract works out
from both ELO ratings how much of it they risk. The winner gets the other player's risk minus a fixed 2% fee. Everything
a player can take out collects in one balance, which they claim.

**Status: unaudited testnet prototype. Do not use it with real funds yet.** See [Before mainnet](#before-mainnet).

## Setup

You need [Foundry](https://getfoundry.sh) and Node.js 18 or newer. From this directory:

```sh
npm ci
forge build
```

npm installs OpenZeppelin and forge-std too, so there are no git submodules.

## Tests

```sh
forge test          # unit, fuzz and invariant tests
npm run test:ts     # signs with viem, plays matches on a temporary local chain and recalculates the odds
```

`npm run test:ts` starts its own `anvil` with new random keys and stops it afterwards.

## Match lifecycle

```
None --createMatch--> Open --joinMatch--> Active --settle---------> Settled
                       +--cancelMatch--> Cancelled <--refundExpired--+ (from Active)
```

| Step | Who | What happens |
| --- | --- | --- |
| `createMatch(id, deposit, elo, expiresAt, signature)` | Host | Deposits any amount within the limits. Needs a USDC approval first. |
| `joinMatch(id, deposit, elo, expiresAt, signature)` | Opponent | Deposits their own amount. Both risks and the refund deadline are fixed now. |
| `cancelMatch(id)` | Host | Before anyone joins: the whole deposit is sent back. |
| `settle(id, winner, signature)` | Anyone | Adds the winnings to the winner's balance. A zero `winner` is a draw: both get their risk back, no fee. |
| `refundExpired(id)` | Either player | After the deadline (1 hour by default): both get their risk back. |
| `claim()` | Anyone with a balance | Sends the caller their whole balance. |

- **Tickets.** Creating and joining need a ticket signed by the server. It lets one wallet take one seat of one match
  with one rating, and it expires.
- **Failed payments.** USDC can block addresses. If it refuses a returned deposit or the fee, the amount is added to the
  recipient's balance, and everyone else is still paid.
- **Pausing** stops only `createMatch` and `joinMatch`. Players can always get out.
- **Ids** can never be reused, even after a cancellation.
- **Late results** are still accepted after the deadline, until a player takes the refund.

## How the prize is calculated

The rating difference gives the stronger player's chance of winning a first-to-6 match. It is capped at 90%, which
applies from a difference of 133. The chances in between are interpolated:

| Difference | 0 | 20 | 40 | 60 | 80 | 100 | 120 | 133 or more |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Chance | 50% | 57.74% | 65.18% | 72.06% | 78.17% | 83.40% | 87.71% | 90% |

Each player risks an amount proportional to their chance. One of them risks their whole deposit, and the rest of the
other's deposit can be claimed at once. The fee is 2% of what the loser risked.

Example: the host is rated 100 higher and both deposit 10 USDC. The host risks 10 and the opponent 1.990407, so the
opponent can claim 8.009593 right after joining.

| Result | Host | Opponent | Collector |
| --- | --- | --- | --- |
| Host wins | +1.950599 | -1.990407 | 0.039808 |
| Opponent wins | -10 | +9.80 | 0.20 |

`quote` returns both risks for any deposits and ratings, and `winChance` returns the chance. Both use the same code as
`joinMatch`.

## What the server must do

[`ts/signatures.ts`](ts/signatures.ts) shows how to sign. This is the EIP-712 data:

| Part | Value |
| --- | --- |
| Domain | `name: "PotEscrow"`, `version: "1"`, `chainId`, `verifyingContract` |
| Ticket | `Ticket(bytes32 id,address player,uint8 seat,uint16 elo,uint40 expiresAt)`. Seat 1 is the host, seat 2 the opponent. |
| Result | `Result(bytes32 id,address winner)` |

1. **Use a new random id for every match**, and let tickets expire after 5 minutes.
2. **Check the match on-chain before starting the game**, after a few confirmations: both players, both deposits and
   the status. Never rely on what a client says.
3. **End every game well before the refund deadline.** After it, the losing player can take a refund before the result
   arrives.
4. **Sign exactly one result per match, and submit it promptly.** If you signed two, whichever is submitted first counts.

The server has not been connected to this contract yet.

## Deploy to Base Sepolia

Base Sepolia is Base's test network (chain ID `84532`). Its ETH and USDC are free and worth nothing. Finish
[Setup](#setup) first, and run everything below from this directory in one terminal.

### 1. Prepare the wallets

| Setting | What it is | Needs |
| --- | --- | --- |
| `DEPLOYER_PRIVATE_KEY` | Pays for the deployment and gets no rights over the contract. Use a new throwaway wallet. | Base Sepolia ETH |
| `OWNER_ADDRESS` | Can pause new matches and change settings. Keep its key safe. | ETH only to change settings |
| `SIGNER_ADDRESS` | The wallet that signs tickets and results. The signing service will need its key later. | Nothing |
| `COLLECTOR_ADDRESS` | Receives the 2% fee on winnings. | Nothing |

Use a different wallet for each. `cast wallet new` creates one and prints its address and private key.

Get Base Sepolia ETH for the deployer's address from one of
[Base's faucets](https://docs.base.org/base-chain/network-information/network-faucets). The deployment costs well under
0.001 ETH.

### 2. Fill in the settings

```sh
cp .env.example .env
```

Edit `.env`. Git ignores it. On Base Sepolia, `USDC_ADDRESS` is `0x036CbD53842c5426634e7929541eC2318f3dCF7e`; check it
against [Circle's list](https://developers.circle.com/stablecoins/usdc-contract-addresses).

Then load the settings and check the deployer's balance:

```sh
set -a; source .env; set +a
cast balance --ether "$(cast wallet address "$DEPLOYER_PRIVATE_KEY")" --rpc-url "$BASE_SEPOLIA_RPC_URL"
```

The balance must be above 0. The simulation in the next step does not notice an empty wallet.

### 3. Simulate

This sends nothing:

```sh
forge script script/Deploy.s.sol --rpc-url "$BASE_SEPOLIA_RPC_URL"
```

Check that the chain ID is `84532` and that every printed address is right. USDC cannot be changed after deployment.

### 4. Deploy

```sh
forge script script/Deploy.s.sol --rpc-url "$BASE_SEPOLIA_RPC_URL" --broadcast
```

Wait for `ONCHAIN EXECUTION COMPLETE & SUCCESSFUL`, then save the address printed after `PotEscrow:`. It is also in
`broadcast/Deploy.s.sol/84532/run-latest.json`, which Git ignores.

### 5. Check the contract

```sh
ESCROW=0xYourDeployedAddress
for getter in usdc owner signer collector; do
  echo "$getter: $(cast call "$ESCROW" "$getter()(address)" --rpc-url "$BASE_SEPOLIA_RPC_URL")"
done
```

The four addresses must match `.env`. You can also open `https://sepolia.basescan.org/address/<address>`.

### 6. Publish the source code

This lets anyone read the contract on a block explorer. `ESCROW` is still set from step 5:

```sh
ARGS=$(cast abi-encode "constructor(address,address,address,address)" \
  "$USDC_ADDRESS" "$OWNER_ADDRESS" "$SIGNER_ADDRESS" "$COLLECTOR_ADDRESS")

# Blockscout, no API key needed
forge verify-contract "$ESCROW" src/PotEscrow.sol:PotEscrow --chain 84532 --constructor-args "$ARGS" \
  --verifier blockscout --verifier-url https://base-sepolia.blockscout.com/api/ --watch

# BaseScan, with a free Etherscan API key in ETHERSCAN_API_KEY
forge verify-contract "$ESCROW" src/PotEscrow.sol:PotEscrow --chain 84532 --constructor-args "$ARGS" \
  --verifier etherscan --etherscan-api-key "$ETHERSCAN_API_KEY" --watch
```

A match also needs tickets, which only the signer can issue. The signing service will do that. Until then, use
[`ts/signatures.ts`](ts/signatures.ts) and test USDC for two player wallets from [Circle's faucet](https://faucet.circle.com).

### If something goes wrong

| Message | Fix |
| --- | --- |
| `Insufficient funds for gas` | The deployer has no Base Sepolia ETH. ETH on Sepolia or Base mainnet does not count. |
| `environment variable ... not found` | Load the settings again: `set -a; source .env; set +a`. |
| `429` or timeouts | The public RPC limits requests. Wait, or put another provider's Base Sepolia URL in `.env`. |

Every deployment creates a new, separate contract. To replace one, `pause()` the old contract and deploy again.

## Owner settings

| Function | Default | Limits |
| --- | --- | --- |
| `setDepositBounds` | 1 to 100 USDC | Minimum at least 0.01. Applies to new deposits, also in matches already open. |
| `setTimeout` | 1 hour | 15 minutes to 24 hours. Applies to matches joined afterwards. |
| `setSigner` | From deployment | Unused tickets and results of the old signer stop working. |
| `setCollector` | From deployment | Also applies to matches being played. |
| `pause`, `unpause` | Not paused | |

The 2% fee and the odds are fixed in the code and cannot be changed. Ownership moves in two steps: `transferOwnership`,
then `acceptOwnership` from the new owner.

## What you have to trust

- **The signer decides ratings and winners.** A stolen signer key cannot pay an outside wallet, but a thief can join
  matches as a player and sign themselves as the winner. If that happens: `pause()`, then `setSigner(newAddress)`.
- **The owner can replace the signer**, so the owner has the same power.
- **Players can lower their rating on purpose** to get better odds. The 90% cap limits what that can earn, but does not
  prevent it.
- **USDC's issuer** can block any address, including this contract. Then nothing can be paid out until it is unblocked.

## Before mainnet

- Get an independent audit.
- Use a multisig as the owner.
- Keep the signer key in a key management service or on hardware.
- Add an overall time limit to 1v1 games.
- Get legal advice: staking money on games is regulated in many countries.
````

- [ ] **Step 7: Run everything**

````sh
forge test && forge fmt --check && forge lint
npm run test:ts
git grep -n 'MatchEscrow\|signResult.ts\|RESULT_SIGNER_ADDRESS\|FEE_RECIPIENT_ADDRESS' -- . || echo 'no old names'
````

Expected: 55 Foundry tests and 5 TypeScript tests pass, there are no lint warnings, and the last command prints `no old names`.

- [ ] **Step 8: Try the deployment on a private local chain.** This uses a new random key and no public network:

````sh
anvil --host 127.0.0.1 --port 18599 --chain-id 84532 --silent & ANVIL=$!
sleep 2
RPC=http://127.0.0.1:18599
export DEPLOYER_PRIVATE_KEY=0x$(openssl rand -hex 32)
cast rpc anvil_setBalance "$(cast wallet address "$DEPLOYER_PRIVATE_KEY")" 0x8ac7230489e80000 --rpc-url $RPC
export USDC_ADDRESS=$(forge create test/mocks/MockUSDC.sol:MockUSDC --rpc-url $RPC \
  --private-key "$DEPLOYER_PRIVATE_KEY" --broadcast | sed -n 's/^Deployed to: //p')
export OWNER_ADDRESS=0x1111111111111111111111111111111111111111
export SIGNER_ADDRESS=0x2222222222222222222222222222222222222222
export COLLECTOR_ADDRESS=0x3333333333333333333333333333333333333333
forge script script/Deploy.s.sol --rpc-url $RPC --broadcast | tee /dev/stderr | grep 'COMPLETE & SUCCESSFUL'
ESCROW=$(jq -r '.transactions[0].contractAddress' broadcast/Deploy.s.sol/84532/run-latest.json)
for getter in usdc owner signer collector; do
  echo "$getter: $(cast call "$ESCROW" "$getter()(address)" --rpc-url $RPC)"
done
kill $ANVIL
````

Expected: `ONCHAIN EXECUTION COMPLETE & SUCCESSFUL`, and the four printed addresses match the exported ones. `broadcast/` is git-ignored.

- [ ] **Step 9: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add contracts
git commit -m "feat: deploy the pot escrow and remove the match escrow" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

## After this plan

Not part of any task, because it needs your wallets: deploy to Base Sepolia with `contracts/README.md`. It can wait until part 3, which is the first to use the contract. Pushing these commits does not change the live site, because the release workflow ignores `contracts/` and `docs/`.
