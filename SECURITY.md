# Security Policy

## Reporting a vulnerability

**Do not** open a public GitHub issue for security problems. Email the
details — including reproduction steps, affected version, and impact — to:

> security@forged.local *(replace with the project maintainer's address)*

We aim to:
- acknowledge the report within **2 business days**
- provide an initial assessment within **5 business days**
- ship a fix and a public advisory within **30 days** for high-severity issues

If you don't get a response in 5 business days, escalate by re-sending with
"ESCALATION" in the subject line.

## Supported versions

Until the project ships a tagged 1.0 release, only the latest commit on `main`
is supported. After 1.0 we'll publish the support window per release line.

## Disclosure timeline

We follow coordinated disclosure:
1. Reporter contacts maintainers privately.
2. Maintainers confirm + develop a fix in a private branch.
3. Fix lands on `main` and is released.
4. Public advisory published within 7 days of the release, crediting the reporter.

## Hall of fame

Past reporters (with permission) will be listed here once we have any.

## Out of scope

- Self-hosted instances misconfigured by the operator (e.g. running over plain
  HTTP, or running with default admin password). These are operational issues.
- Vulnerabilities in upstream dependencies — please report those upstream
  first; we'll bump the dependency once a fix is available.
- Findings from automated scanners with no demonstrated impact.

## What's in scope

- Anything that lets an unauthenticated user read or write data they shouldn't.
- Anything that escalates a regular user to admin.
- Anything that lets a user-supplied input execute on the server (RCE, SQLi
  past the parameterized layer, command injection in CI workflow handling).
- Bypasses of branch protection, deployment approval gates, or audit logging.
- Cookie / session vulnerabilities (fixation, missing flags under TLS).
