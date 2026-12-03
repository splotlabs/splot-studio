#!/usr/bin/env bash
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

set -u

if [[ $# != 6 ]]; then
    echo "Usage: $0 ENGINE VALIDATION_INPUT A B BASELINE NEW_REPORT_DIRECTORY" >&2
    exit 2
fi
engine=$1
input=$2
a=$3
b=$4
baseline=$5
reports=$6
mkdir -- "$reports" || exit 2

run_check() {
    local report=$1 status=0
    shift
    "$engine" "$@" --json --report "$report" >/dev/null || status=$?
    if [[ -s "$report" ]]; then
        case "$status" in
            0) return 0 ;;
            3|4|5)
                echo "Check failed (engine exit $status). See $report." >&2
                return 1
                ;;
        esac
    fi
    echo "Check could not finish (engine exit $status). Check the engine diagnostics." >&2
    return 2
}

validation=0
regression=0
run_check "$reports/validation.json" validate "$input" --strict || validation=$?
run_check "$reports/regression.json" regress "$a" "$b" --baseline "$baseline" || regression=$?

if (( validation == 2 || regression == 2 )); then
    exit 2
fi
if (( validation == 1 || regression == 1 )); then
    exit 1
fi
