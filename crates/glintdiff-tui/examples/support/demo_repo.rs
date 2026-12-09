//! The demo repository the documentation screenshots are rendered from (`snap_tui --demo-repo <DIR>`).
//!
//! It is a small checkout service on a feature branch: source in three languages, a test, a
//! Markdown page with front matter, an image, a manifest and a lockfile. The review state is
//! written through the same `glintdiff-core` calls the apps make: two files are marked
//! reviewed, a follow-up commit then turns one hunk stale, and there are review comments with
//! an agent reply. The pull request, its checks and threads, and the issues are stored as a
//! sync would cache them, so the `PR & Jira` tab has content without a network.
//!
//! Everything is fixed text and fixed commit dates, so every run builds the same repository.
//! Nothing outside the given directory is read or written, and the `origin` remote is a URL
//! that is never contacted.

use std::path::Path;
use std::process::Command;

use chrono::{TimeZone, Utc};

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::autolinks::Autolink;
use glintdiff_core::comment_labels::SystemLabel;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::providers::{
    CiCheck, IssueInfo, PrReviewThread, PrThreadComment, PullRequestInfo,
};
use glintdiff_core::store::{AnchorKind, AuthorKind, DiffSide, NewComment, ReviewStatus};

type DemoResult<T> = Result<T, Box<dyn std::error::Error>>;

/// The feature branch of the demo. Its issue key matches the `PROJ-` pattern stored below.
const BRANCH: &str = "proj-142-totals";
/// The image of the demo: this repository's own icon.
const LOGO_PNG: &[u8] = include_bytes!("../../../../assets/glintdiff-icon-256.png");

/// Builds the demo repository in `dir`, which must not exist yet or be empty.
pub fn create(dir: &Path) -> DemoResult<()> {
    if dir.exists() && std::fs::read_dir(dir)?.next().is_some() {
        return Err(format!(
            "{} is not empty; name a new or empty directory for the demo repository",
            dir.display()
        )
        .into());
    }
    std::fs::create_dir_all(dir)?;

    // The base branch.
    git(dir, &["init", "--quiet", "--initial-branch", "main"])?;
    git(
        dir,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/checkout.git",
        ],
    )?;
    write(dir, "README.md", README_OLD)?;
    write(dir, "Cargo.toml", &CARGO_TOML.replace("{version}", "0.4.1"))?;
    write(dir, "Cargo.lock", &CARGO_LOCK.replace("{version}", "0.4.1"))?;
    write(dir, "src/lib.rs", "pub mod pricing;\n")?;
    write(dir, "src/pricing.rs", PRICING_OLD)?;
    write(dir, "web/cart.ts", CART_OLD)?;
    write(dir, "scripts/reconcile.py", RECONCILE_OLD)?;
    commit(dir, 0, "Checkout service with pricing and cart totals")?;

    // The feature branch as its author pushed it.
    git(dir, &["switch", "--quiet", "--create", BRANCH])?;
    write(dir, "src/pricing.rs", PRICING_NEW)?;
    write(dir, "web/cart.ts", CART_NEW)?;
    write(dir, "tests/pricing_test.rs", PRICING_TEST)?;
    write(dir, "Cargo.toml", &CARGO_TOML.replace("{version}", "0.5.0"))?;
    write(dir, "Cargo.lock", &CARGO_LOCK.replace("{version}", "0.5.0"))?;
    commit(
        dir,
        1,
        "PROJ-142: clamp discounts and saturate order totals\n\nFixes #37",
    )?;
    write(dir, "README.md", README_NEW)?;
    write(dir, "docs/pricing.md", PRICING_DOC)?;
    write(dir, "scripts/reconcile.py", RECONCILE_NEW)?;
    std::fs::create_dir_all(dir.join("docs/images"))?;
    std::fs::write(dir.join("docs/images/logo.png"), LOGO_PNG)?;
    commit(dir, 2, "Document the pricing rules\n\nRefs: PROJ-142")?;

    // The first review pass: two files are read and marked reviewed.
    {
        let ws = open(dir)?;
        mark_reviewed(&ws, "src/pricing.rs")?;
        mark_reviewed(&ws, "web/cart.ts")?;
    }

    // The author's follow-up to the review. Only the hunk it touches goes stale.
    write(
        dir,
        "src/pricing.rs",
        &PRICING_NEW.replace(DISCOUNT_BEFORE, DISCOUNT_AFTER),
    )?;
    commit(dir, 3, "Saturate the discount reduction")?;

    let ws = open(dir)?;
    add_comments(&ws)?;
    add_external_context(&ws)?;
    Ok(())
}

fn open(dir: &Path) -> DemoResult<ReviewWorkspace> {
    Ok(ReviewWorkspace::open(
        dir,
        None,
        DiffTarget::BranchAndWorkingTree,
    )?)
}

/// Marks a changed file reviewed the way `v` does: every hunk, with the snapshot that
/// "Since Last Review" compares against.
fn mark_reviewed(ws: &ReviewWorkspace, path: &str) -> DemoResult<()> {
    let (entries, _) = ws.load_file_entries()?;
    let entry = entries
        .iter()
        .find(|entry| entry.stat.path == path)
        .ok_or_else(|| format!("{path} is not a changed file of the demo"))?;
    let focused = ws.load_focused_file(&entry.stat, &DiffOptions::default(), false)?;
    ws.mark_file_status(
        &entry.stat,
        Some(&focused.diff),
        focused.blobs.new_bytes.as_deref(),
        ReviewStatus::Reviewed,
    )?;
    Ok(())
}

/// A comment on the line of the new side that holds `needle`.
fn comment_on(
    ws: &ReviewWorkspace,
    path: &str,
    needle: &str,
    tag: SystemLabel,
    body: &str,
) -> DemoResult<i64> {
    let (entries, _) = ws.load_file_entries()?;
    let entry = entries
        .iter()
        .find(|entry| entry.stat.path == path)
        .ok_or_else(|| format!("{path} is not a changed file of the demo"))?;
    let focused = ws.load_focused_file(&entry.stat, &DiffOptions::default(), false)?;
    let line = focused
        .blobs
        .new_text
        .lines()
        .position(|text| text.contains(needle))
        .ok_or_else(|| format!("{path} has no line with '{needle}'"))? as u32
        + 1;
    let hunk = focused
        .diff
        .hunks
        .iter()
        .find(|hunk| (hunk.new_start..hunk.new_start + hunk.new_count).contains(&line))
        .ok_or_else(|| format!("line {line} of {path} is in no hunk"))?;
    let comment = ws.store.add_comment(&NewComment {
        session_id: ws.session.id,
        path: Some(path.to_string()),
        anchor_kind: AnchorKind::Line,
        side: DiffSide::New,
        start_line: Some(line),
        end_line: Some(line),
        hunk_hash: Some(hunk.hunk_hash.clone()),
        label: tag.as_str().to_string(),
        blocking: tag.blocks(),
        body: body.to_string(),
        snippet: Some(needle.trim().to_string()),
    })?;
    Ok(comment.id)
}

fn add_comments(ws: &ReviewWorkspace) -> DemoResult<()> {
    let change = comment_on(
        ws,
        "src/pricing.rs",
        "let reduction",
        SystemLabel::Change,
        "Use saturating_mul before dividing by 100 to avoid i64 overflow on large order totals.",
    )?;
    ws.store.add_reply(
        change,
        AuthorKind::Agent,
        "coding-agent",
        "Done: apply_discount now uses saturating_mul and saturating_sub, with a test for \
         i64::MAX.",
    )?;
    ws.store.mark_comment_addressed(change)?;
    comment_on(
        ws,
        "src/pricing.rs",
        "/ 10_000",
        SystemLabel::Question,
        "Should vat_cents round half-up instead of truncating?",
    )?;
    comment_on(
        ws,
        "web/cart.ts",
        "MAX_DISCOUNT_PERCENT = 100",
        SystemLabel::Nit,
        "Share this limit with the server instead of repeating it here.",
    )?;
    Ok(())
}

/// The pull request and issues of the branch, stored as a sync caches them.
fn add_external_context(ws: &ReviewWorkspace) -> DemoResult<()> {
    let fetched_at = Utc
        .with_ymd_and_hms(2026, 3, 2, 9, 30, 0)
        .single()
        .ok_or("invalid demo date")?;
    ws.store.upsert_autolink(&Autolink {
        key_prefix: "PROJ-".to_string(),
        url_template: "https://jira.example.com/browse/PROJ-<num>".to_string(),
        is_alphanumeric: false,
    })?;
    let check = |name: &str, status: &str, conclusion: Option<&str>| CiCheck {
        name: name.to_string(),
        status: status.to_string(),
        conclusion: conclusion.map(str::to_string),
        details_url: None,
    };
    let thread_comment = |id: &str, author: &str, body: &str| PrThreadComment {
        id: id.to_string(),
        author: author.to_string(),
        body: body.to_string(),
        created_at: fetched_at,
        ..Default::default()
    };
    ws.store.upsert_pr_cache(
        ws.session.id,
        &PullRequestInfo {
            provider: "github".to_string(),
            number: 128,
            url: "https://github.com/acme/checkout/pull/128".to_string(),
            title: "PROJ-142: Clamp discounts and saturate order totals".to_string(),
            body: PR_DESCRIPTION.to_string(),
            base_ref: "main".to_string(),
            head_ref: BRANCH.to_string(),
            state: "open".to_string(),
            checks: vec![
                check("cargo test", "completed", Some("success")),
                check("cargo clippy", "completed", Some("success")),
                check("web lint", "in_progress", None),
            ],
            threads: vec![
                PrReviewThread {
                    id: "thread-1".to_string(),
                    path: "src/pricing.rs".to_string(),
                    line: Some(34),
                    side: DiffSide::New,
                    is_resolved: false,
                    comments: vec![
                        thread_comment(
                            "c1",
                            "mira",
                            "Can a negative rate reach vat_cents? The cart API accepts one.",
                        ),
                        thread_comment("c2", "jonas", "Good catch, I will clamp it in the API."),
                    ],
                    ..Default::default()
                },
                PrReviewThread {
                    id: "thread-2".to_string(),
                    path: "web/cart.ts".to_string(),
                    line: Some(21),
                    side: DiffSide::New,
                    is_resolved: true,
                    comments: vec![thread_comment(
                        "c3",
                        "mira",
                        "Math.floor matches the server's integer division.",
                    )],
                    ..Default::default()
                },
            ],
            fetched_at,
            ..Default::default()
        },
    )?;
    for issue in [
        IssueInfo {
            description_md: "A bulk order of 40,000 units wraps the subtotal to a negative \
                             amount."
                .to_string(),
            acceptance_criteria_md: Some(
                "- Totals never wrap, whatever the quantity\n- A discount is between 0 and 100 \
                 percent"
                    .to_string(),
            ),
            fetched_at,
            ..IssueInfo::new(
                glintdiff_core::issues::IssueId::from_legacy(
                    "atlassian-mcp",
                    "https://jira.example.com/browse/PROJ-142",
                    "PROJ-142",
                    None,
                ),
                "PROJ-142",
                "atlassian-mcp",
                "https://jira.example.com/browse/PROJ-142",
                "Order totals overflow for bulk orders",
                glintdiff_core::issues::state::jira_state(
                    Some("indeterminate"),
                    "In Progress",
                    None,
                ),
            )
        },
        IssueInfo {
            fetched_at,
            ..IssueInfo::new(
                glintdiff_core::issues::IssueId::from_legacy(
                    "github",
                    "https://github.com/acme/checkout/issues/37",
                    "#37",
                    None,
                ),
                "#37",
                "github",
                "https://github.com/acme/checkout/issues/37",
                "A discount above 100% makes the total negative",
                glintdiff_core::issues::state::github_issue_state("open", None),
            )
        },
    ] {
        ws.store.upsert_issue_cache(&issue)?;
    }
    Ok(())
}

fn write(dir: &Path, rel: &str, content: &str) -> DemoResult<()> {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)?;
    Ok(())
}

/// Stages everything and commits it at a fixed time, `step` hours after the first commit.
fn commit(dir: &Path, step: u32, message: &str) -> DemoResult<()> {
    git(dir, &["add", "--all"])?;
    let date = format!("2026-03-02T{:02}:00:00+00:00", 8 + step);
    git_with_date(dir, &["commit", "--quiet", "--message", message], &date)
}

fn git(dir: &Path, args: &[&str]) -> DemoResult<()> {
    git_with_date(dir, args, "2026-03-02T08:00:00+00:00")
}

/// Runs `git` in `dir` without the user's or the system's configuration, so the commits do not
/// depend on the machine (no signing, no hooks path, no templates).
fn git_with_date(dir: &Path, args: &[&str], date: &str) -> DemoResult<()> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Jonas Berg")
        .env("GIT_AUTHOR_EMAIL", "jonas@example.com")
        .env("GIT_COMMITTER_NAME", "Jonas Berg")
        .env("GIT_COMMITTER_EMAIL", "jonas@example.com")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(())
}

const PRICING_OLD: &str = r#"//! Pricing and discount calculation.

#[derive(Debug, Clone, PartialEq)]
pub struct LineItem {
    pub sku: String,
    pub unit_cents: i64,
    pub quantity: u32,
}

/// Computes the subtotal in cents.
pub fn subtotal_cents(items: &[LineItem]) -> i64 {
    let mut total = 0;
    for item in items {
        total += item.unit_cents * item.quantity as i64;
    }
    total
}

/// Formats an amount in cents as a decimal string.
pub fn format_cents(amount: i64) -> String {
    let sign = if amount < 0 { "-" } else { "" };
    let cents = amount.unsigned_abs();
    format!("{sign}{}.{:02}", cents / 100, cents % 100)
}

/// Applies a percentage discount to a subtotal.
pub fn apply_discount(subtotal: i64, percent: i64) -> i64 {
    subtotal - (subtotal * percent / 100)
}

/// Splits an amount evenly, giving the remainder to the first parts.
pub fn split_evenly(amount: i64, parts: u32) -> Vec<i64> {
    let parts = i64::from(parts.max(1));
    let (share, rest) = (amount / parts, amount % parts);
    (0..parts).map(|i| share + i64::from(i < rest)).collect()
}

/// Rough tax estimate used by the legacy checkout.
pub fn legacy_tax_estimate(subtotal: i64) -> i64 {
    subtotal / 5
}
"#;

const PRICING_NEW: &str = r#"//! Pricing and discount calculation, overflow-safe.

#[derive(Debug, Clone, PartialEq)]
pub struct LineItem {
    pub sku: String,
    pub unit_cents: i64,
    pub quantity: u32,
}

/// Computes the subtotal in cents, saturating at `i64::MAX`.
pub fn subtotal_cents(items: &[LineItem]) -> i64 {
    items.iter().fold(0i64, |sum, item| {
        let count = i64::from(item.quantity);
        let line = item.unit_cents.saturating_mul(count);
        sum.saturating_add(line)
    })
}

/// Formats an amount in cents as a decimal string.
pub fn format_cents(amount: i64) -> String {
    let sign = if amount < 0 { "-" } else { "" };
    let cents = amount.unsigned_abs();
    format!("{sign}{}.{:02}", cents / 100, cents % 100)
}

/// Applies a percentage discount, clamped to `0..=100`.
pub fn apply_discount(subtotal: i64, percent: i64) -> i64 {
    if subtotal <= 0 {
        return 0;
    }
    let clamped = percent.clamp(0, 100);
    subtotal - (subtotal * clamped / 100)
}

/// Splits an amount evenly, giving the remainder to the first parts.
pub fn split_evenly(amount: i64, parts: u32) -> Vec<i64> {
    let parts = i64::from(parts.max(1));
    let (share, rest) = (amount / parts, amount % parts);
    (0..parts).map(|i| share + i64::from(i < rest)).collect()
}

/// Calculates VAT in cents for a rate given in basis points.
pub fn vat_cents(subtotal: i64, rate_bps: i64) -> i64 {
    subtotal.saturating_mul(rate_bps) / 10_000
}
"#;

/// The line of `PRICING_NEW` the follow-up commit replaces, and what it becomes.
const DISCOUNT_BEFORE: &str = "    subtotal - (subtotal * clamped / 100)\n";
const DISCOUNT_AFTER: &str = "    let reduction = subtotal.saturating_mul(clamped) / 100;\n    \
                              subtotal.saturating_sub(reduction)\n";

const PRICING_TEST: &str = r#"use checkout::pricing::{LineItem, apply_discount, subtotal_cents, vat_cents};

fn item(unit_cents: i64, quantity: u32) -> LineItem {
    LineItem {
        sku: "SKU-1".to_string(),
        unit_cents,
        quantity,
    }
}

#[test]
fn subtotal_saturates_instead_of_wrapping() {
    let items = [item(i64::MAX, 2), item(1_000, 3)];
    assert_eq!(subtotal_cents(&items), i64::MAX);
}

#[test]
fn discount_is_clamped_to_the_subtotal() {
    assert_eq!(apply_discount(10_000, 150), 0);
    assert_eq!(apply_discount(10_000, -20), 10_000);
    assert_eq!(apply_discount(i64::MAX, 50), i64::MAX / 2 + 1);
}

#[test]
fn vat_uses_basis_points() {
    assert_eq!(vat_cents(10_000, 2_500), 2_500);
}
"#;

const CART_OLD: &str = r#"import { formatCents } from "./format";

export interface CartLine {
  sku: string;
  unitCents: number;
  quantity: number;
}

export function cartTotal(lines: CartLine[]): number {
  return lines.reduce((sum, line) => sum + line.unitCents * line.quantity, 0);
}

export function renderTotal(lines: CartLine[], discountPercent: number): string {
  const total = cartTotal(lines);
  return formatCents(total - (total * discountPercent) / 100);
}
"#;

const CART_NEW: &str = r#"import { formatCents } from "./format";

const MAX_DISCOUNT_PERCENT = 100;

export interface CartLine {
  sku: string;
  unitCents: number;
  quantity: number;
}

export function cartTotal(lines: CartLine[]): number {
  return lines.reduce((sum, line) => sum + line.unitCents * line.quantity, 0);
}

export function clampDiscount(percent: number): number {
  return Math.min(Math.max(percent, 0), MAX_DISCOUNT_PERCENT);
}

export function renderTotal(lines: CartLine[], discountPercent: number): string {
  const total = cartTotal(lines);
  const discount = Math.floor((total * clampDiscount(discountPercent)) / 100);
  return formatCents(total - discount);
}
"#;

const RECONCILE_OLD: &str = r#""""Compares the order ledger with the totals the checkout reported."""

import csv
import sys


def read_totals(path):
    with open(path, newline="") as handle:
        return {row["order"]: int(row["total_cents"]) for row in csv.DictReader(handle)}


def reconcile(ledger, reported):
    return [order for order, total in ledger.items() if reported.get(order) != total]


if __name__ == "__main__":
    mismatches = reconcile(read_totals(sys.argv[1]), read_totals(sys.argv[2]))
    print(f"{len(mismatches)} orders differ")
"#;

const RECONCILE_NEW: &str = r#""""Compares the order ledger with the totals the checkout reported."""

import csv
import sys

MAX_TOTAL_CENTS = 2**63 - 1


def read_totals(path):
    with open(path, newline="") as handle:
        return {row["order"]: int(row["total_cents"]) for row in csv.DictReader(handle)}


def reconcile(ledger, reported):
    return [order for order, total in ledger.items() if reported.get(order) != total]


def saturated(totals):
    """Orders whose total hit the ceiling and need a manual check."""
    return sorted(order for order, total in totals.items() if total >= MAX_TOTAL_CENTS)


if __name__ == "__main__":
    ledger, reported = read_totals(sys.argv[1]), read_totals(sys.argv[2])
    mismatches = reconcile(ledger, reported)
    print(f"{len(mismatches)} orders differ, {len(saturated(reported))} saturated")
"#;

const CARGO_TOML: &str = r#"[package]
name = "checkout"
version = "{version}"
edition = "2024"

[dependencies]
"#;

const CARGO_LOCK: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 4

[[package]]
name = "checkout"
version = "{version}"
"#;

const README_OLD: &str = r#"# Checkout

Pricing, discounts and cart totals for the Acme store.

## Layout

| Path | What it holds |
| --- | --- |
| `src/pricing.rs` | Subtotals and discounts, in cents |
| `web/cart.ts` | The cart total shown in the browser |
| `scripts/reconcile.py` | Nightly check of the ledger against reported totals |
"#;

const README_NEW: &str = r#"# Checkout

![Checkout logo](docs/images/logo.png)

Pricing, discounts and cart totals for the Acme store. Amounts are whole cents in an `i64`,
and every sum **saturates** instead of wrapping.

## Layout

| Path | What it holds |
| --- | --- |
| `src/pricing.rs` | Subtotals, discounts and VAT, in cents |
| `web/cart.ts` | The cart total shown in the browser |
| `scripts/reconcile.py` | Nightly check of the ledger against reported totals |
| `docs/pricing.md` | The pricing rules, with examples |

## Rules

- [x] A discount is clamped to `0..=100` percent
- [x] Totals saturate at `i64::MAX`
- [ ] VAT rounds half-up

```rust
let total = apply_discount(subtotal_cents(&items), 15);
```

> Rates are basis points: `2_500` is 25%.
"#;

const PRICING_DOC: &str = r#"---
title: Pricing rules
owner: checkout-team
status: draft
tags: [pricing, discounts, vat]
---

# Pricing rules

All amounts are whole cents. See [the README](../README.md) for the layout.

| Rule | Example | Result |
| --- | --- | ---: |
| Discount above 100% | `apply_discount(10_000, 150)` | `0` |
| Negative discount | `apply_discount(10_000, -20)` | `10_000` |
| VAT at 25% | `vat_cents(10_000, 2_500)` | `2_500` |

## Overflow

A subtotal that would pass `i64::MAX` stays there, and the nightly reconcile script lists
the order for a manual check.
"#;

const PR_DESCRIPTION: &str = r#"## Summary

Closes #37. Order totals no longer wrap for bulk orders (PROJ-142): sums saturate and a
discount is clamped to `0..=100` percent.

## Checklist

- [x] Saturating subtotal
- [x] Clamped discount in `pricing.rs` and `cart.ts`
- [ ] Half-up rounding for VAT

| Case | Before | After |
|:-----|-------:|------:|
| 150% discount | negative total | `0` |
| 40,000 units | wraps | saturates |

```rust
let reduction = subtotal.saturating_mul(clamped) / 100;
```
"#;
