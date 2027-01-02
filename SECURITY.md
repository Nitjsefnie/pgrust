# Security policy

## Reporting a vulnerability

Use a [private report](https://github.com/Nitjsefnie/pgrust/security/advisories/new). Do not open a public issue, and do not
publish the hole before a release carries its fix.

A report is easiest to act on with the image or commit it was seen on, the statements or the script that show it, and what
PostgreSQL 18 does with the same ones. Crashes of the server count, as do reads or writes past a role's rights or past row
security, memory errors, and lost or damaged data.

## What is covered

The server, its tools and the published image of this repository. Fixes land on `main` and go out with the next release; older
releases get none, so run the [newest one](https://github.com/Nitjsefnie/pgrust/releases/latest).

Holes that PostgreSQL publishes are followed here by a [scheduled check](.github/workflows/postgres-cves.yml), which files an
issue for each. One that PostgreSQL itself has goes to [its own security team](https://www.postgresql.org/support/security/).

Test only against a server you run yourself. There is no bounty and no promised time of response.
