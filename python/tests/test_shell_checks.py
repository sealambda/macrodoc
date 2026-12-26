# SPDX-License-Identifier: MPL-2.0
"""Tests of the library checks in `scripts/m-common.sh`."""

import subprocess
from pathlib import Path

import pytest

M_COMMON = Path(__file__).parents[2] / "scripts" / "m-common.sh"


def run_check(command: str, pattern: str = "libssl|OPENSSL_") -> subprocess.CompletedProcess[str]:
    script = f"""
        set -euo pipefail
        source "$1"
        tool() {{ {command}; }}
        assert_output_lacks "$2" "forbidden library" tool
        echo passed
    """
    return subprocess.run(
        ["bash", "-c", script, "bash", str(M_COMMON), pattern],
        capture_output=True,
        text=True,
        check=False,
    )


@pytest.mark.parametrize("command", ["echo libonnxruntime.so", "true"])
def test_passes_without_a_match(command: str) -> None:
    result = run_check(command)
    assert result.returncode == 0, result.stderr
    assert result.stdout == "passed\n"


@pytest.mark.parametrize(
    "command",
    [
        "echo libssl.so.3",
        # A pipe to `grep -q` misses this one: the match comes first in more output than a pipe holds.
        "echo OPENSSL_init; seq 200000",
    ],
)
def test_fails_on_a_forbidden_library(command: str) -> None:
    result = run_check(command)
    assert result.returncode == 1
    assert "FAIL: forbidden library" in result.stderr


@pytest.mark.parametrize("command", ["false", "echo libonnxruntime.so; return 1", "no-such-tool"])
def test_fails_when_the_tool_fails(command: str) -> None:
    result = run_check(command)
    assert result.returncode == 1
    assert "its check did not run" in result.stderr


def test_fails_on_a_broken_pattern() -> None:
    assert run_check("echo libonnxruntime.so", pattern="(").returncode == 1
