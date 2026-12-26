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
