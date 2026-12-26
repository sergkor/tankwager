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
