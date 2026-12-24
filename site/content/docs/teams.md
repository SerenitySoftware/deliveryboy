---
title: "Teams"
description: "The paid hosted service for teams that need shared history, approvals, schedules, and isolated runners."
weight: 7
---

Delivery Boy Teams is the paid hosted service for teams that need shared control around releases. <span data-teams-closed>Billing is live. Public signup is invite-only for now.</span><span data-teams-open hidden>Public signup and billing are open.</span>

Teams is optional. Without it, the CLI still runs on your machine and connects directly to your targets. A release does not pass through Delivery Boy infrastructure.

## What stays free and local

The `deliver` CLI continues to work without an account or hosted service. Local and CI users keep:

- `.deliver.yml` in their repository;
- plan, preflight, deploy, verify, and rollback commands;
- local secret providers and SSH targets;
- the built-in deployers.

## What Teams includes

Teams adds:

- shared run history and logs;
- roles and approval rules;
- schedules and notifications;
- Slack controls;
- isolated remote runners;
- managed retention, audit, and support.

The service does not require moving basic release logic out of your repository.

## Plans

The `deliver` CLI is free. Delivery Boy Teams is one flat price: **$99 / organization / month**, billed in USD through Stripe. Members, pipelines, and runs are not counted for the price.

**Free** is for individuals and small teams just getting started:

- 1 active pipeline
- 3 team members
- 50 runs per calendar month (UTC)
- **$0 / month.** No credit card required.

**Teams** is for teams that need more pipelines, members, and run capacity:

- Unlimited active pipelines, team members, and runs
- **$99 / organization / month.** Billed in USD through Stripe.

<span data-teams-closed>Invited organizations start with a <strong>14-day Teams trial</strong> — no credit card required. If the organization has not subscribed when the trial ends, it moves to Free.</span><span data-teams-open hidden>Every new organization starts with a <strong>14-day Teams trial</strong> — no credit card required. If the organization has not subscribed when the trial ends, it moves to Free.</span>

Organization owners can cancel from Billing settings through the Customer Portal. Cancellation takes effect at the end of the paid period; Teams access continues until then.

See [Pricing](/pricing/) for the current plan details.

## Get started

<p data-teams-closed>Access is invite-only while public signup stays closed. An invited organization gets Teams access immediately through the 14-day trial. Subscribe from Billing settings to continue after the trial ends.</p>
<p data-teams-open hidden>A new organization gets Teams access immediately through the 14-day trial. Subscribe from Billing settings to continue after the trial ends.</p>
<div class="actions teams-access-links" data-teams-open hidden>
<a class="button button-primary" href="/signup">Start 14-day trial</a>
<a class="button button-quiet" href="/login">Sign in</a>
</div>
