//! What the hosts of one `doctor` run add up to: their requests, sessions, spend, offered
//! savings, and what their settings save against the defaults.
//!
//! Each host sums its own figures beside its report, so a destination's text still never
//! carries its scan. The hosts' figures are added as they are: a history copied between hosts
//! counts on each.

use serde::{Deserialize, Serialize};

use crate::defaults::Credit;
use crate::doctor::{Fix, How, Placed, Saved, Total, place};
use crate::model::{CheckResult, Estimate, HistoricalCost, Margin, Report, Request, Scan};
use crate::report::{Spend, about, approx};

/// One host's figures, or the sum of several.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub requests: u64,
    /// The input and output tokens the requests recorded, cache reads and writes included.
    pub tokens: u64,
    /// Sessions, each subagent counted with the session that spawned it.
    pub sessions: u64,
    /// What the requests cost at API prices.
    pub spend: Spent,
    /// What the hosts spend every 30 days at their windows' rates, the base of a saving's share.
    pub monthly: f64,
    /// What the changes the report offers save every 30 days.
    pub savings: Total,
    /// What the settings save every 30 days against the defaults; None under `--defaults`,
    /// where every setting is its default.
    pub credit: Option<Credit>,
}

impl Totals {
    /// One host's report, the changes it offers, and what its settings save against the
    /// defaults, None under `--defaults`.
    pub fn new(report: &Report, fixes: &[Fix], credit: Option<Credit>) -> Self {
        let spend = Spend::new(report);
        let mut savings = Total::of(fixes);
        savings.set_share(spend.rate());
        let Counts {
            requests,
            tokens,
            sessions,
            ..
        } = Counts::of(&report.scan, None);
        Totals {
            requests,
            tokens,
            sessions,
            spend: spend.spent,
            monthly: spend.monthly(),
            savings,
            credit,
        }
    }

    /// Another host's figures added to these.
    pub fn merge(&mut self, other: &Totals) {
        self.requests += other.requests;
        self.tokens += other.tokens;
        self.sessions += other.sessions;
        self.spend.merge(&other.spend);
        self.monthly += other.monthly;
        self.savings.merge(&other.savings);
        self.savings.set_share(self.rate());
        // Every host runs with the same `--defaults`, so either both have a credit or neither.
        if let (Some(credit), Some(other)) = (&mut self.credit, &other.credit) {
            credit.merge(other);
        }
    }

    /// What these figures count, for a progress line.
    pub fn counts(&self) -> Counts {
        Counts {
            requests: self.requests,
            tokens: self.tokens,
            sessions: self.sessions,
            spend: Some(self.spend),
        }
    }

    /// The line naming what the settings save against the defaults, each percent of the
    /// spend of `whose`, such as "these hosts'"; None under `--defaults`.
    pub fn credit(&self, whose: &str) -> Option<String> {
        let credit = self.credit.as_ref()?;
        Some(credit.text(self.rate(), whose))
    }

    /// What the hosts spend every 30 days, and what kind of total that is.
    pub fn rate(&self) -> Rate {
        Rate {
            usd: self.monthly,
            base: self.spend.base(),
        }
    }
}

/// A change a check found, and the edit the walk would make for it, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub saved: Saved,
    /// The walk lists an edit two lines make once, so it is counted once.
    pub edit: Option<How>,
}

impl Finding {
    /// The change saving `saved`, carried out as `how`.
    pub fn new(saved: Saved, how: How) -> Self {
        let edit = matches!(how, How::Edit(_)).then_some(how);
        Finding { saved, edit }
    }
}

/// What a host's checks have found so far, for a progress line while its settings are checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checked {
    /// How many checks are done, of `of`.
    pub done: usize,
    pub of: usize,
    /// The changes found so far.
    found: Vec<Finding>,
    /// What `found` saves together, summed as each check lands so a redraw only reads it.
    savings: Total,
    /// What the settings checked so far save against the defaults; None under `--defaults`.
    /// The tools, skills and MCP servers already off join once the report is formatted.
    pub credit: Option<Credit>,
}

impl Checked {
    /// Nothing checked yet of `of` checks, with a credit unless every setting is its default.
    pub fn new(of: usize, defaults: bool) -> Self {
        Checked {
            of,
            credit: (!defaults).then(Credit::default),
            ..Checked::default()
        }
    }

    /// One check's `results` in `scan`, counted as their report lines and the walk count them.
    pub fn check(&mut self, results: &[CheckResult], scan: &Scan) {
        let mut found = vec![];
        for result in results {
            let (baseline, finding) = crate::report::check_tally(result, scan);
            if let (Some(credit), Some(baseline)) = (&mut self.credit, &baseline) {
                credit.add(baseline);
            }
            found.extend(finding);
        }
        self.find(found);
    }

    /// Changes found, joining those found before.
    pub fn find(&mut self, found: impl IntoIterator<Item = Finding>) {
        self.found.extend(found);
        self.savings = self.sum();
    }

    /// What the changes found so far save together, their shares unknown until the spend is
    /// summed.
    pub fn savings(&self) -> Total {
        self.savings
    }

    /// The changes found so far counted as the walk lists them: biggest saving first, an
    /// edit two lines make once, with the first line's saving, and an edit that wants a
    /// setting another line sets at another value as a step by hand.
    fn sum(&self) -> Total {
        let mut found: Vec<&Finding> = self.found.iter().collect();
        found.sort_by(|a, b| crate::report::by_saving(a.saved.saving, b.saved.saving));
        let manual = How::Manual {
            step: String::new(),
            reason: String::new(),
        };
        let mut listed: Vec<&How> = vec![];
        let mut total = Total::default();
        for finding in found {
            let how = finding.edit.as_ref().unwrap_or(&manual);
            match place(&listed, how) {
                Placed::Same(_) => continue,
                Placed::Conflicts(_) => listed.push(&manual),
                Placed::New => listed.push(how),
            }
            total.count(&finding.saved);
        }
        total
    }
}

/// What a tally that holds only while a default is the other value ends with.
pub(crate) const BILLING: &str = ", depending on billing";

/// One kind of figure after another as a progress line tallies them, each with its qualifier.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tallied {
    /// What was measured, estimates included.
    pub measured: Option<String>,
    /// What holds only while a default is the other value, saving and costing apart.
    pub up_to: Vec<String>,
    /// How many differ, or change, by amounts not measured, when none was measured.
    pub unmeasured: Option<String>,
}

/// What a progress line counts: requests, their tokens and sessions as a report's header
/// counts them, and what they cost once priced.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    pub requests: u64,
    pub tokens: u64,
    pub sessions: u64,
    /// None until prices load.
    pub spend: Option<Spent>,
}

impl Counts {
    /// What a scan's selected requests count to, as its report's header counts them, with
    /// what they cost when `historical` prices them.
    pub fn of(scan: &Scan, historical: Option<&[HistoricalCost]>) -> Self {
        Counts {
            requests: scan.coverage.requests,
            tokens: scan.requests.iter().map(tokens).sum(),
            sessions: crate::report::sessions(scan),
            spend: historical.map(Spent::of),
        }
    }

    /// Another host's counts added to these; the spend only while both have one.
    pub fn merge(&mut self, other: &Counts) {
        self.requests += other.requests;
        self.tokens += other.tokens;
        self.sessions += other.sessions;
        self.spend = match (&mut self.spend, &other.spend) {
            (Some(spend), Some(other)) => {
                spend.merge(other);
                Some(*spend)
            }
            _ => None,
        };
    }
}

/// What requests cost at API prices, extrapolated over the ones that could not be priced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spent {
    /// The total, extrapolated over unpriced requests, plus `floor`.
    pub usd: f64,
    /// How far the extrapolated part may be off; None when nothing was extrapolated.
    pub margin: Option<Margin>,
    /// What the groups that priced none of their requests are known to cost, a lower bound
    /// with nothing to extrapolate from.
    pub floor: f64,
    /// Whether some group priced none of its requests, even one with no known charge.
    pub partial: bool,
}

impl Spent {
    /// What groups of requests cost, each group a profile's history.
    pub fn of(groups: &[HistoricalCost]) -> Self {
        Self::estimated(
            groups
                .iter()
                .map(|g| (g.estimate, g.cost.known_usd.to_f64())),
        )
    }

    /// What groups of requests cost from each group's estimate, None when it priced none of
    /// its requests, and what its requests are known to cost.
    pub fn estimated(groups: impl IntoIterator<Item = (Option<Estimate>, f64)>) -> Self {
        let mut usd = 0.0;
        // Each group is a separate sample, so their errors are independent and their margins
        // add in quadrature.
        let mut variance = 0.0;
        let (mut extrapolated, mut unmeasured, mut floor, mut partial) = (false, false, 0.0, false);
        for (estimate, known) in groups {
            match estimate {
                Some(estimate) => {
                    usd += estimate.usd;
                    match estimate.margin {
                        None => {}
                        Some(Margin::Usd(m)) => {
                            extrapolated = true;
                            variance += m * m;
                        }
                        Some(Margin::Unmeasured) => unmeasured = true,
                    }
                }
                None => {
                    usd += known;
                    floor += known;
                    partial = true;
                }
            }
        }
        Spent {
            usd,
            margin: if unmeasured {
                Some(Margin::Unmeasured)
            } else {
                extrapolated.then(|| Margin::Usd(variance.sqrt()))
            },
            floor,
            partial,
        }
    }

    /// Another host's spend added to this one. Hosts are separate samples, so their margins
    /// combine in quadrature.
    pub fn merge(&mut self, other: &Spent) {
        self.usd += other.usd;
        self.margin = Margin::independent(self.margin, other.margin);
        self.floor += other.floor;
        self.partial |= other.partial;
    }

    /// What a share of this spend is of.
    pub fn base(&self) -> Base {
        Base {
            partial: self.partial,
            extrapolated: self.margin.is_some(),
        }
    }

    /// The spend as a report's header writes it, such as "~$9,392 ± $4.72", "at least $120",
    /// or "~$9,392 ± $4.72 plus at least $120" when only some groups priced nothing.
    pub fn text(&self) -> String {
        let measured = self.usd - self.floor;
        if !self.partial {
            approx(self.usd, self.margin, "")
        } else if measured == 0.0 && self.margin.is_none() {
            format!("at least {}", about(self.floor))
        } else if self.floor > 0.0 {
            format!(
                "{} plus at least {}",
                approx(measured, self.margin, ""),
                about(self.floor)
            )
        } else {
            format!(
                "{} plus requests with no known price",
                approx(measured, self.margin, "")
            )
        }
    }
}

/// What a share of spend is divided by: whether some group priced none of its requests, so the
/// spend counts only their known part, and whether the rest is extrapolated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub partial: bool,
    pub extrapolated: bool,
}

impl Base {
    /// How a share of this spend reads, its figure exact or bounded above when `capped`. Only a
    /// spend that is a lower bound, partial with nothing extrapolated, bounds a share from
    /// above; an extrapolated one can exceed what was really spent.
    pub fn reads(self, capped: bool) -> Reads {
        match (self.partial, self.extrapolated, capped) {
            (false, _, _) => Reads::Whole,
            (true, false, true) => Reads::AtMost,
            _ => Reads::Rough,
        }
    }
}

impl std::ops::BitOr for Base {
    type Output = Base;

    /// The base of hosts' spends added up: partial or extrapolated where any is.
    fn bitor(self, other: Base) -> Base {
        Base {
            partial: self.partial || other.partial,
            extrapolated: self.extrapolated || other.extrapolated,
        }
    }
}

/// How a share of spend may be read, ordered from the most to the least it claims.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Reads {
    /// Of a spend that counts every request, priced or extrapolated: as it is.
    #[default]
    Whole,
    /// Of a lower bound, its figure exact or bounded above: the true share is at most it.
    AtMost,
    /// Of an incomplete spend, as no bound: roughly.
    Rough,
}

/// A figure's share of a spend, and how it may be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Portion {
    /// The figure divided by the spend.
    pub of: f64,
    pub reads: Reads,
}

impl std::ops::Add for Portion {
    type Output = Portion;

    /// Two shares of one spend added, read as loosely as the looser one.
    fn add(self, other: Portion) -> Portion {
        Portion {
            of: self.of + other.of,
            reads: self.reads.max(other.reads),
        }
    }
}

/// A spend every 30 days, the base of a saving's share.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub usd: f64,
    pub base: Base,
}

impl Rate {
    /// `usd` over the same time as a share of this spend, `capped` when `usd` is exact or
    /// bounded above; None when the spend is none.
    pub fn share(&self, usd: f64, capped: bool) -> Option<Portion> {
        (self.usd > 0.0).then(|| Portion {
            of: usd / self.usd,
            reads: self.base.reads(capped),
        })
    }
}

impl std::ops::Add for Rate {
    type Output = Rate;

    /// Hosts' rates added up.
    fn add(self, other: Rate) -> Rate {
        Rate {
            usd: self.usd + other.usd,
            base: self.base | other.base,
        }
    }
}

impl std::iter::Sum for Rate {
    fn sum<I: Iterator<Item = Rate>>(rates: I) -> Rate {
        rates.fold(Rate::default(), |a, b| a + b)
    }
}

#[cfg(test)]
impl From<f64> for Portion {
    /// A share `of` a whole spend.
    fn from(of: f64) -> Portion {
        Portion {
            of,
            reads: Reads::Whole,
        }
    }
}

#[cfg(test)]
impl From<f64> for Rate {
    /// A whole spend of `usd` every 30 days.
    fn from(usd: f64) -> Rate {
        Rate {
            usd,
            base: Base::default(),
        }
    }
}

/// The input and output tokens a request recorded; a count a record left out adds none.
pub fn tokens(r: &Request) -> u64 {
    r.parts
        .iter()
        .map(|p| {
            let u = &p.usage;
            // Input counts cache reads and writes; output counts reasoning.
            u.input.unwrap_or(0).max(0) as u64 + u.output.unwrap_or(0).max(0) as u64
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two lines that make one edit, such as a compaction window for two profiles sharing a
    /// settings file, count once as the walk lists them: the bigger saving's line keeps it.
    /// Each line that wants another value for the setting is left by hand and counts.
    #[test]
    fn an_edit_two_checks_find_counts_once() {
        use crate::doctor::{Edit, Op, Patch};
        let edit = |value: i64| {
            How::Edit(Patch {
                file: "/home/u/.claude/settings.json".into(),
                harness: crate::model::Harness::Claude,
                edits: vec![Edit {
                    path: vec!["autoCompactWindow".into()],
                    value: value.into(),
                    op: Op::Set,
                }],
            })
        };
        let finding = |usd, how| {
            let saved = Saved {
                saving: Some(usd),
                margin: None,
                verb: "saves",
            };
            Finding::new(saved, how)
        };
        let manual = || How::Manual {
            step: "by hand".into(),
            reason: "synthetic".into(),
        };
        let mut checked = Checked::new(2, false);
        checked.find(vec![
            finding(20.0, edit(400_000)),
            finding(50.0, edit(400_000)),
            finding(7.0, edit(300_000)),
            // Steps by hand are never the same edit.
            finding(3.0, manual()),
            finding(3.0, manual()),
        ]);
        let tallied = checked.savings().tally(true);
        assert_eq!(tallied.measured.as_deref(), Some("found $63/mo more"));
        // Two lines that want the window the bigger saving's line doesn't are each left by
        // hand, so both count, as the walk lists them, even when a later check finds the
        // bigger saving.
        let mut checked = Checked::new(2, false);
        checked.find(vec![
            finding(20.0, edit(300_000)),
            finding(10.0, edit(300_000)),
        ]);
        let tallied = checked.savings().tally(true);
        assert_eq!(tallied.measured.as_deref(), Some("found $20/mo more"));
        checked.find(vec![finding(50.0, edit(400_000))]);
        let tallied = checked.savings().tally(true);
        assert_eq!(tallied.measured.as_deref(), Some("found $80/mo more"));
    }

    fn host(requests: u64, usd: f64, margin: Option<Margin>, monthly: f64) -> Totals {
        Totals {
            requests,
            tokens: requests * 10,
            sessions: requests / 10,
            spend: Spent {
                usd,
                margin,
                ..Spent::default()
            },
            monthly,
            ..Totals::default()
        }
    }

    #[test]
    fn hosts_sum_as_they_are_with_independent_margins() {
        let mut total = host(100, 1000.0, Some(Margin::Usd(30.0)), 600.0);
        total.merge(&host(50, 500.0, Some(Margin::Usd(40.0)), 200.0));
        // A host priced in full adds no margin of its own.
        total.merge(&host(1, 10.0, None, 5.0));
        assert_eq!(total.requests, 151);
        assert_eq!(total.tokens, 1510);
        assert_eq!(total.sessions, 15);
        assert_eq!(total.spend.usd, 1510.0);
        assert_eq!(total.monthly, 805.0);
        // 30 and 40 combine as 3-4-5.
        assert_eq!(total.spend.margin, Some(Margin::Usd(50.0)));
        assert_eq!(total.spend.text(), "~$1,510 ± $50");
    }

    #[test]
    fn a_host_with_no_spread_leaves_the_margin_unknown_and_a_floor_stays_a_floor() {
        let mut total = host(10, 100.0, Some(Margin::Usd(5.0)), 10.0);
        total.merge(&host(10, 20.0, Some(Margin::Unmeasured), 10.0));
        assert_eq!(total.spend.margin, Some(Margin::Unmeasured));
        let mut priced_none = host(5, 7.0, None, 1.0);
        priced_none.spend.floor = 7.0;
        priced_none.spend.partial = true;
        let mut total = host(10, 100.0, None, 10.0);
        total.merge(&priced_none);
        assert_eq!(total.spend.text(), "$100 plus at least $7");
    }

    #[test]
    fn a_spend_partly_extrapolated_keeps_its_margin_beside_the_lower_bound() {
        let spend = |usd, margin, floor, partial| Spent {
            usd,
            margin,
            floor,
            partial,
        };
        assert_eq!(spend(100.0, None, 0.0, false).text(), "$100");
        assert_eq!(
            spend(100.0, Some(Margin::Usd(4.0)), 0.0, false).text(),
            "~$100 ± $4"
        );
        assert_eq!(spend(100.0, None, 100.0, true).text(), "at least $100");
        // One profile extrapolated, another with nothing priced: never a bare "at least".
        assert_eq!(
            spend(130.0, Some(Margin::Usd(4.0)), 30.0, true).text(),
            "~$100 ± $4 plus at least $30"
        );
        // A profile with nothing priced and no known charge still marks the total partial.
        assert_eq!(
            spend(100.0, Some(Margin::Usd(4.0)), 0.0, true).text(),
            "~$100 ± $4 plus requests with no known price"
        );
    }

    /// A share read "at most" never understates the share of what was really spent, and the
    /// spends where it could are read roughly instead.
    #[test]
    fn a_share_reads_as_a_bound_only_where_the_true_share_cannot_exceed_it() {
        let estimate = |usd, margin| Some(Estimate { usd, margin });
        // A profile priced in full at $90 and one that priced nothing, known to cost $10 of
        // what really came to $30: the spend, $100, is short of the $120 spent.
        let floor = Spent::estimated([(estimate(90.0, None), 90.0), (None, 10.0)]);
        let line = floor.base().reads(true);
        assert_eq!(line, Reads::AtMost);
        assert!(20.0 / 120.0 <= 20.0 / floor.usd);
        // A line that is itself extrapolated or a lower bound bounds nothing.
        assert_eq!(floor.base().reads(false), Reads::Rough);
        // Extrapolated to $90 ± $20 where $70 was spent: the spend, $100, passes the $80 spent,
        // so the true share of a $20 line, 25%, exceeds its 20%.
        let over = Spent::estimated([
            (estimate(90.0, Some(Margin::Usd(20.0))), 60.0),
            (None, 10.0),
        ]);
        assert!(20.0 / 80.0 > 20.0 / over.usd);
        assert_eq!(over.base().reads(true), Reads::Rough);
        // A whole spend reads as it is, and hosts' spends add up as loosely as the loosest.
        let whole = Spent::estimated([(estimate(90.0, Some(Margin::Usd(20.0))), 60.0)]);
        assert_eq!(whole.base().reads(false), Reads::Whole);
        let rate = |spent: &Spent| Rate {
            usd: spent.usd,
            base: spent.base(),
        };
        assert_eq!((rate(&whole) + rate(&floor)).base.reads(true), Reads::Rough);
        assert_eq!(
            [rate(&floor), rate(&floor)]
                .into_iter()
                .sum::<Rate>()
                .share(20.0, true),
            Some(Portion {
                of: 0.1,
                reads: Reads::AtMost
            })
        );
        assert_eq!(rate(&Spent::default()).share(1.0, true), None);
        let sum = Portion::from(0.1)
            + Portion {
                of: 0.2,
                reads: Reads::AtMost,
            };
        assert_eq!(sum.reads, Reads::AtMost);
        assert!((sum.of - 0.3).abs() < 1e-12);
    }

    #[test]
    fn credits_add_up_and_take_their_share_of_every_hosts_spend() {
        use crate::defaults::{Baseline, Saving};
        let host = |monthly, usd| Totals {
            monthly,
            credit: Some(Credit::of(&[Baseline {
                default: "5m".into(),
                saving: Saving::Saves(usd),
                margin: None,
            }])),
            ..Totals::default()
        };
        // 10% of $1,000 and 3% of $3,000 are 5% of the $4,000 together.
        let mut total = host(1000.0, 100.0);
        total.merge(&host(3000.0, 100.0));
        assert_eq!(
            total.credit("these hosts'").unwrap(),
            "Compared with defaults, your settings save about $200/mo, 5% of these hosts' spend. Overlapping settings may save less."
        );
        // Under --defaults no host has one.
        assert_eq!(Totals::default().credit("this host's"), None);
    }

    #[test]
    fn a_history_on_two_hosts_counts_on_each() {
        let one = host(7, 12.5, None, 12.5);
        let mut total = one.clone();
        total.merge(&one);
        assert_eq!(
            (total.requests, total.sessions, total.spend.usd),
            (14, 0, 25.0)
        );
    }
}
