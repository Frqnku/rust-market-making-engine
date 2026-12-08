# Plan revision 5 qualification evidence (archived)

This directory holds the offline qualification of plan revision 5, which ran
on 2026-12-08 before campaigns 1 and 2. Correction R3-F1 (plan revision 6)
writes its own results to `../windows-msvc/` and `../linux-wsl/`, so the
revision 5 results were moved here first.

The files were extracted unchanged from the audit archive delivered after
campaign 2: `lot-08-c-r3-audit.zip`, 2,134 paths, SHA-256
`7d1f2f1c33259c3f49ab6b65f3d9b6b53c216d3e07d0b4c88b8a18bcbb74c21f`. The
extracted paths are
`docs/benchmarks/08-c-r3-final-read-only-qualification/{windows-msvc,linux-wsl,probes}/`
and the revision 5 `plan.md`, `qualify.py` and `mutate.py` (307 files). The
scripts are kept for reference only. They load sibling lots' scripts by
relative path, so run them from the parent directory if they are ever
replayed.

Revision 5 results:

| Item | Windows MSVC | Linux WSL2 |
| --- | --- | --- |
| Workspace tests | 689 passed, 0 failed, 9 ignored | identical |
| Qualification steps | 24/24 | 24/24 |
| Inherited checks | 29/29 | 29/29 |
| Gateway probes | 4/4 | 4/4 |
| Fingerprints | 446 lines | identical |
| R3 mutations | 49/49 detected | 49/49 detected |
| R1 mutations | 24/24 detected | 24/24 detected |

Campaigns 1 and 2 ran on the revision 5 binary. Their verdicts (both NOT
QUALIFIED) are recorded in `../campaign-1/` and `../campaign-2/`.
