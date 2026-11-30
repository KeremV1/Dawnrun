# Security policy

## Reporting a vulnerability

Please report security problems **privately** using GitHub's security advisories:
<https://github.com/KeremV1/Dawnrun/security/advisories/new>

Do not open a public issue for a vulnerability. Include the affected version, the platform, and steps
that reproduce the problem. This is a spare-time project, so fixes are best effort.

## What Dawnrun does, and what that means

Dawnrun runs your own coding agents (Codex and Claude Code) unattended, through their own CLIs and on
your own subscriptions. To work without a person at the keyboard it runs them **with permission
prompts turned off, inside the folders you choose**. Anything an agent can do in such a folder, it can
do without asking. Only queue prompts you trust, and only point Dawnrun at folders where that is
acceptable (use version control; Dawnrun also keeps snapshots of a job's folder before and after each
run).

Dawnrun does not send your prompts or files anywhere except to the agents you configured. It has no
account system and no telemetry.

## Scope

In scope: unsafe defaults, path handling in queue and project folders, command injection through file
or folder names, and the built-in MCP server that team leads use to delegate to teammates.

Out of scope: what an agent chooses to do inside a folder you let it run in, and vulnerabilities in
the agent CLIs themselves (report those to their vendors).

## Supported versions

Only the latest release receives fixes.
