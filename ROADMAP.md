# Sorrel Roadmap

Last updated: 2026-12-25

The launch target is a hosted collaboration product for teams working with
coding agents: **recoverable work, isolated execution, and consequential review**.
Current behavior belongs in [docs/STATUS.md](docs/STATUS.md); releases and
changelogs record shipped work. These are future milestones, not shipped claims.

## 1. Validate an invite-only hosted pilot

Move the pilot to personal invitation links and validate them at the real HTTPS
origin: sign-in, expiry, sign-out, a new link, and revoked access. The pilot no
longer depends on WorkOS. A standard provider (GitHub or any OIDC provider) stays an
open decision for when teams need one; two logins of one person never count as an
independent reviewer. Configure exact
Core organization/project/repository grants. Test two teams through the browser
proxy, including private metadata, counters, objects, reviews and CLI uploads.
Exercise restart and backup restoration on the intended host. Verify actual
release assets; an intended build matrix does not establish download availability.

Acceptance: an invited teammate signs in, finds the shared project, connects a
disposable checkout, uploads a lane and reviews recorded changes without editing
policy JSON, signing the CLI in with `sorrel login` instead of manual bearer
tokens.
Desktop remote-Hub selection and secure credentials follow the verified session
path.

## 2. Make daily agent work recoverable and isolated

1. Assess linked Git/SDK support, changing the lane of an existing isolated
   directory and finer locks from real use.
2. Connect advisory claims to authenticated remote coordination and explicit
   cleanup/retention. Keep expiry separate from authorization and execution
   isolation; local leases must not look like a sandbox or permission boundary.

Combine parallel work locally, before a pull request or proposal exists:

1. Test the combined result of chosen lanes in a directory of its own, with a
   workflow job, and say which lanes and snapshots it was made of. Lanes and
   working files stay as they are.
2. When the combination fails but each lane passes alone, find the smallest set of
   lanes that fails together.
3. Include work that is not recorded yet in the warning of `sorrel lane conflicts`,
   if agents turn out to record too late for it.

Nothing here merges, resolves or records on its own; each step is a command and an
MCP tool.

Acceptance: two agents work separately, submit focused changes and recover from
an abandoned or incorrect operation without losing each other's files. Retain recovery records through migrations and future garbage collection.

## 3. Make reviews consequential

Validate the filesystem proposal-integration path with operator-wired trusted
external test reporters in a credentialed pilot. Extend resolution of first-class
conflicts and CI/provider ergonomics only after the exact-candidate approval,
required-check and receipt/recovery contracts hold under pilot use. Distributed
writers and storage migrations need an independently validated transaction model.

Acceptance: real trusted test results gate the reviewed candidate in pilot use,
and operators can diagnose stale evidence or interrupted publication without
inventing approval/check success. Manual “Mark as merged” remains explicitly
separate from receipt-backed integration.

## 4. Give agents a small, useful integration surface

The MCP adapter (`sorrel mcp`) covers local work, stacked lanes, submission, run
results and the state of proposals and checks.

Let the Hub integrate the reviews of stacked lanes in order, once the integration
contracts of section 3 hold under pilot use. Add authorized streaming of run logs
to the Hub.

## 5. Expand into a dependable team product

Add self-service team/workspace provisioning through previously authorized Core
authority, invitations, scoped agent credentials, revocation and an operator audit
trail. Add pagination, tenant quotas, abuse controls and versioned migrations with
preflight backups. Test disaster recovery. Garbage collection needs a preview
and retention for checkpoints, active reviews and in-flight work.

Sign native distribution after remote sessions and recovery settle. Stabilize an
embedding API when concrete MCP/SDK/native integrations demonstrate the needed
boundary. Keep Convex migration, hosted compute and marketplace work behind
observed pilot demand.

## Market validation and launch

[Git worktrees](https://git-scm.com/docs/git-worktree),
[Jujutsu](https://docs.jj-vcs.dev/latest/git-compatibility/) and
[GitButler](https://docs.gitbutler.com/ai-agents/parallel-agents) already address
Git-compatible parallel workflows (sources checked 2026-10-14). Sorrel must
show a complete delegation → verification → review → integration → recovery loop.
A new object model and the phrase “agent-native” do not establish demand.

Recruit 3–5 agent-tool teams as design partners. Trial their disposable repositories;
record first successful upload/review, time to that outcome, where help was needed
and return use the next week. Interview users who stop as well as those who succeed.
Keep private source, tokens and prompts out of marketing analytics.

After the pilot gates pass, publish a real workflow recording, honest release
announcement and reproducible setup. Invite feedback through existing GitHub issue
forms. Share the demo in relevant developer/agent-tool communities under their
current posting rules. Broad Show HN/Product Hunt promotion follows a usable
integration/recovery story. Keep ad spend at zero until users complete onboarding
and return without hands-on operator help.

## Performance

Measure pilot repositories before making speed claims. Preserve existing benchmark
baselines and warm status/history budgets; investigate packing, indexes, large
blobs and lazy fetch when observed workloads identify the limiting operation.
