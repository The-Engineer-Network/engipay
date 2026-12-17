# Security Vulnerability Findings

This document tracks known security vulnerabilities in dependencies and their status.

## Status: Clean

As of the initial implementation of automated vulnerability scanning (Issue #903), no known vulnerabilities were found in the dependency tree.

## Scanning Coverage

### Rust Dependencies (cargo-deny)
- **Advisories**: Checks RustSec advisory database for known vulnerabilities
- **Licenses**: Ensures all dependencies use approved open-source licenses
- **Bans**: Prevents duplicate versions and banned crates
- **Schedule**: Runs on every PR and weekly on Monday at 00:00 UTC

### npm Dependencies (npm audit)
- **Level**: High and critical vulnerabilities only
- **Schedule**: Runs on every PR and weekly on Monday at 00:00 UTC

## How to Handle New Findings

When CI detects a new vulnerability:

1. **For Rust dependencies**:
   ```bash
   cd backend
   cargo deny check advisories
   ```
   - Update the vulnerable crate: `cargo update -p <crate-name>`
   - If no fix is available, document in `backend/deny.toml` under `advisories.ignore` with justification
   - Consider replacing the crate if unmaintained

2. **For npm dependencies**:
   ```bash
   npm audit
   npm audit fix
   ```
   - If `npm audit fix` doesn't resolve it, check for manual updates
   - Use `npm audit fix --force` only after reviewing breaking changes
   - Document workarounds in this file if no fix is available

## Current Exceptions

None. All dependencies are free of known vulnerabilities.

---

**Last updated**: Initial scan (Issue #903)
