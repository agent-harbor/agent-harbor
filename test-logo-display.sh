#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Test script to verify the Agent Harbor logo displays correctly in different multiplexers

echo "Testing Agent Harbor Logo Display"
echo "=================================="
echo ""

# Test the colored circles
echo "Logo Icon (colored circles):"
printf "  \e[38;2;135;206;250m〇\e[0m\n"
printf " \e[38;2;100;149;237m〇\e[38;2;135;206;250m〇\e[38;2;176;224;230m〇\e[0m\n"
printf "\e[38;2;135;206;250m〇〇\e[0m \e[38;2;176;224;230m〇\e[38;2;230;230;250m〇\e[0m\n"
printf " \e[38;2;176;224;230m〇〇\e[38;2;230;230;250m〇\e[0m\n"
printf "  \e[38;2;230;230;250m〇\e[0m\n"
echo ""

# Test the ASCII text
echo "Logo Text (cyan):"
echo -e "\e[36m    _                    _     _   _            _               \e[0m"
echo -e "\e[36m   / \\   __ _  ___ _ __ | |_  | | | | __ _ _ __| |__   ___  _ __ \e[0m"
echo -e "\e[36m  / _ \\ / _\` |/ _ \\ '_ \\| __| | |_| |/ _\` | '__| '_ \\ / _ \\| '__|\e[0m"
echo -e "\e[36m / ___ \\ (_| |  __/ | | | |_  |  _  | (_| | |  | |_) | (_) | |   \e[0m"
echo -e "\e[36m/_/   \\_\\__, |\\___|_| |_|\\__| |_| |_|\\__,_|_|  |_.__/ \\___/|_|   \e[0m"
echo -e "\e[36m        |___/                                                    \e[0m"
echo ""

echo "✓ If you can see colored circles and cyan text above, the logo will display correctly!"
echo ""
echo "Terminal Info:"
echo "  TERM: $TERM"
echo "  TERM_PROGRAM: ${TERM_PROGRAM:-not set}"
echo "  TMUX: ${TMUX:-not in tmux}"
