# Security Policy

## Reporting a vulnerability

Please **do not** report security vulnerabilities through public issues.

Report them privately through the **Security → Report a vulnerability** tab of this repository (GitHub Private Vulnerability Reporting). Include:

- the type of issue and its impact,
- steps to reproduce,
- the affected version or commit.

Reports are answered as soon as possible. Once a fix is released, the reporter is credited in the release notes if they wish.

Areas of particular interest: SigV4 verification, isolation between users, session and OAuth handling, and anything that could expose Drive refresh tokens.

## Supported versions

Security fixes are released only for the latest version on the `main` branch.
