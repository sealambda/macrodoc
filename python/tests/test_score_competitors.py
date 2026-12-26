# SPDX-License-Identifier: MPL-2.0

"""Tests for the veraPDF verdict of the competitor benchmark."""

import xml.etree.ElementTree as ET

import pytest

from macrodoc_dev.bench.score_competitors import _is_declared_pdfa_compliant


def _report(profile: str, failed: int) -> str:
    compliant = "true" if failed == 0 else "false"
    return (
        f'<validationReport profileName="{profile} validation profile" isCompliant="{compliant}">'
        f'<details failedRules="{failed}" failedChecks="{failed}"/></validationReport>'
    )


@pytest.mark.parametrize(
    ("reports", "expected"),
    [
        ([("PDF/A-3u", 0)], True),
        ([("PDF/A-3u", 1)], False),
        ([("PDF/UA-1", 0)], False),
        ([("PDF/UA-1", 1), ("PDF/A-3u", 0)], True),
        ([("PDF/A-3u", 0), ("PDF/A-4", 1)], False),
        ([], False),
    ],
    ids=["pdfa", "pdfa-fails", "only-pdfua", "pdfua-fails", "one-pdfa-fails", "no-report"],
)
def test_only_pdfa_reports_decide(reports: list[tuple[str, int]], expected: bool) -> None:
    job = ET.fromstring(f"<job>{''.join(_report(*r) for r in reports)}</job>")  # noqa: S314
    assert _is_declared_pdfa_compliant(job) is expected
