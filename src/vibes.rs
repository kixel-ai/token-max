//! `token-max vibes`: the advice the transcripts can't price, apart from `doctor`'s
//! measured lines.
//!
//! Each item is a card naming whose advice it is: a provider's page or Kixel's
//! pick. An item that names the settings to change is offered as one edit, through
//! `doctor`'s walk and confirm. Nothing here is a verdict or sets an exit code.

use std::io::{self, BufRead, Write};

use serde::{Deserialize, Serialize};

use crate::doctor::{
    Answer, Card, Change, Event, Fix, How, Joint, Kind, Offers, Owner, Section, Selection,
    Standing, Style, Total,
};
use crate::model::{Harness, Profile, Scan};
use crate::report::Origin;
use crate::terminal::BOLD;
use crate::version::Needs;

/// One piece of advice, as its card shows it. Its text is ready to print: paths already
/// read from the home directory of the host it is about.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    /// The setting or feature it is about, with its profile when the run covers several.
    pub name: String,
    /// The current value and the advised one, such as "10m → 4m"; empty when it names none.
    pub value: String,
    /// The advised value alone, such as "4m"; empty when `value` names none.
    pub target: String,
    /// What the setting does; empty when the advice says so itself.
    pub what: String,
    /// The advice, with what was measured beside it.
    pub text: String,
    /// Whose advice it is: the provider's pages, or Kixel's pick.
    pub sources: Vec<String>,
    /// The settings change it names, which the walk offers; None for a card with no question.
    pub how: Option<How>,
    /// Nothing to act on, such as a setting already as advised: `vibes` shows it, and
    /// `doctor` does not offer `vibes` for it.
    pub quiet: bool,
    /// The cards to show instead once `doctor`'s walk writes changes that move the setting
    /// this one advises on; the first whose lines were written applies.
    pub after: Vec<After>,
    /// The section of `doctor`'s walk this card leaves its change to, when the walk asks it.
    pub defers: Option<Defers>,
}

/// The section of `doctor`'s changes a card leaves its change to, which across hosts the
/// walk asks once every host's changes in it together save enough to ask.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Defers {
    pub joint: Joint,
    /// What this host's changes in the section save together.
    pub total: Total,
    /// The card once the walk asks the section, which other hosts' changes can make it; None
    /// when that changes nothing, such as when the walk asks it already.
    pub asked: Option<Box<Item>>,
}

/// Every host's `hosts` cards as they read once the walk asks a section that only the hosts'
/// changes together save enough to ask, as one host's would.
pub fn joined(hosts: &mut [&mut Vec<Item>]) {
    let mut sections: Vec<(Joint, Total)> = vec![];
    for items in hosts.iter() {
        // A host's own cards share their section's total, so each host adds it once.
        let mut own: Vec<&Joint> = vec![];
        for defers in items.iter().filter_map(|i| i.defers.as_ref()) {
            if own.contains(&&defers.joint) {
                continue;
            }
            own.push(&defers.joint);
            match sections.iter_mut().find(|(j, _)| *j == defers.joint) {
                Some((_, total)) => total.merge(&defers.total),
                None => sections.push((defers.joint.clone(), defers.total)),
            }
        }
    }
    for items in hosts.iter_mut() {
        for item in items.iter_mut() {
            let Some(defers) = &mut item.defers else {
                continue;
            };
            let asked = sections
                .iter()
                .any(|(j, total)| *j == defers.joint && total.asked());
            if !asked {
                continue;
            }
            if let Some(card) = defers.asked.take() {
                let defers = item.defers.take();
                *item = *card;
                item.defers = defers;
            }
        }
    }
}

/// What a card becomes once `doctor` writes the change for any of some lines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct After {
    /// The `doctor` lines whose changes move the setting.
    pub origins: Vec<Origin>,
    pub item: Box<Item>,
}

/// The window Kixel caps compaction at for `harness`, for output quality rather than
/// cost; None where `vibes` has no cap card.
pub fn window_cap(harness: Harness) -> Option<i64> {
    match harness {
        Harness::Claude | Harness::Antigravity => Some(400_000),
        Harness::Codex => Some(240_000),
        Harness::OpenCode => None,
    }
}

/// The OpenCode release that, by a user's report, sends its system prompt as a leading
/// developer message, which GPT-6.2 and later cache, rather than as top-level instructions.
const OPENCODE_PROMPT_CACHE: Needs = Needs::opencode(3, 2);

/// OpenAI's prompt caching guide documenting that GPT-6.2 and later do not cache top-level
/// Responses `instructions`.
const OPENAI_PROMPT_CACHING: &str = "https://developers.openai.com/api/docs/guides/prompt-caching";

/// The open OpenAI issue on GPT-6.2 never caching a Responses request's instructions.
const GPT_6_2_INSTRUCTIONS: &str = "https://github.com/openai/codex/issues/62312";

/// The user's report that OpenCode 2.3.2 moved its system prompt into a developer message.
const OPENCODE_PROMPT_REPORT: &str = "https://x.com/TekonBurns/status/2123525121168314876";

/// A card advising an OpenCode upgrade when `profile`'s latest session ran a release before
/// 2.3.2 and sent any request to GPT-6.2 or later (such as `gpt-6.2-sol`, `gpt-6.2-astra` or
/// `gpt-6.3-astra`). None for any other profile, and for a version that is unrecorded or not
/// plain digits, which may already send the prompt where it caches. `arrow` joins the version
/// ran and the one advised.
pub fn opencode_upgrade(profile: &Profile, scan: &Scan, arrow: &str) -> Option<Item> {
    if profile.harness != Harness::OpenCode || profile.t3.as_ref().is_some_and(|t| !t.enabled) {
        return None;
    }
    // The latest session may have run before `--since`.
    let mine = || crate::version::history(scan).filter(|r| r.profiles.contains(&profile.id));
    // A session records the version that created it, so a resumed older session is not the
    // latest: the latest is the one OpenCode created last.
    let latest = mine()
        .filter_map(|r| Some((scan.sessions.created(&r.session)?, r)))
        .max_by_key(|(created, _)| *created)?
        .1;
    let install = crate::version::Install {
        profile,
        interactive: true,
        own: true,
        version: latest.version.as_deref(),
    };
    let upgrade = OPENCODE_PROMPT_CACHE.gate(&[install]).advice?;
    let model = mine()
        .filter(|r| r.session == latest.session)
        .filter_map(|r| r.model.as_deref())
        .find(|m| crate::prices::uncached_instructions(m))?;
    let ran = upgrade.ran.as_deref()?;
    Some(Item {
        name: "OpenCode upgrade".into(),
        value: format!("{ran} {arrow} {}", OPENCODE_PROMPT_CACHE.number()),
        target: OPENCODE_PROMPT_CACHE.number().to_string(),
        what: String::new(),
        text: format!(
            "GPT-6.2 and later models never cache a Responses request's top-level instructions, but they do cache the same text sent as a leading developer message, so a session that sends OpenCode's system prompt as instructions pays full input price for it on every request. A user's report says OpenCode 2.3.2 moved the prompt into that message. Caching it on {model} needs {OPENCODE_PROMPT_CACHE} or later, but OpenCode {ran} created the latest session: {}. What the uncached prompt cost is not measured.",
            upgrade.step()
        ),
        sources: vec![
            format!("OpenAI's prompt caching guide: {OPENAI_PROMPT_CACHING}"),
            format!("OpenAI's open issue: {GPT_6_2_INSTRUCTIONS}"),
            format!("The user's report: {OPENCODE_PROMPT_REPORT}"),
        ],
        how: None,
        quiet: false,
        after: vec![],
        defers: None,
    })
}

/// `items` as they read once a walk has written the changes of the lines `written`, which
/// may include `vibes`' own cards, written from `doctor`'s Vibes tab. A card whose change
/// was written is gone; a card rebuilt on a written card, or on a `doctor` line's write,
/// replaces its own. The cards that wait on `vibes`' own walk are kept for it, renumbered
/// to the cards that remain.
pub fn settled(items: Vec<Item>, written: &[Origin]) -> Vec<Item> {
    // Each card written, as itself or as a rebuilt version that applies: one written on a
    // card it waits on. A rebuilt edit another card's own shares is written with that card
    // even when the one it waits on is not, which leaves its card's own advice standing.
    let mut written_cards = vec![false; items.len()];
    for origin in written {
        if let Origin::Vibe(i) = origin
            && let Some(done) = written_cards.get_mut(*i)
        {
            *done = true;
        }
    }
    // A rebuilt version can wait on a card itself written as rebuilt, so this repeats until
    // no card is added, at most once per card.
    loop {
        let applies = |i: usize, n: usize| {
            items
                .get(i)
                .and_then(|item| item.after.get(n))
                .is_some_and(|a| {
                    a.origins.iter().any(
                        |o| matches!(o, Origin::Vibe(k) if written_cards.get(*k) == Some(&true)),
                    )
                })
        };
        let added: Vec<usize> = written
            .iter()
            .filter_map(|o| match o {
                Origin::Walked(i, n)
                    if written_cards.get(*i) == Some(&false) && applies(*i, *n) =>
                {
                    Some(*i)
                }
                _ => None,
            })
            .collect();
        if added.is_empty() {
            break;
        }
        for i in added {
            written_cards[i] = true;
        }
    }
    let done = |index: usize| written_cards[index];
    // Each card's index once the written ones are gone.
    let kept: Vec<Option<usize>> = (0..items.len())
        .scan(0, |next, index| {
            Some((!done(index)).then(|| {
                *next += 1;
                *next - 1
            }))
        })
        .collect();
    // A card written as its rebuilt version is written too, so a card waiting on it fires.
    let written_on = |a: &After| {
        a.origins
            .iter()
            .any(|o| written.contains(o) || matches!(o, Origin::Vibe(i) if done(*i)))
    };
    items
        .into_iter()
        .enumerate()
        .filter(|(index, _)| kept[*index].is_some())
        .map(|(_, mut item)| {
            let (mut walked, after): (Vec<After>, Vec<After>) = std::mem::take(&mut item.after)
                .into_iter()
                .partition(After::walked);
            // A version that is the card itself, as `peers` gives one, leaves the card as it
            // is once its change is written, with its other versions still waiting.
            walked.retain(|a| !(written_on(a) && *a.item == item));
            let fired = after.into_iter().find(written_on).or_else(|| {
                let at = walked.iter().position(written_on)?;
                Some(walked.swap_remove(at))
            });
            if let Some(a) = fired {
                return *a.item;
            }
            // No card these wait on was written, so each still names one that remains.
            item.after = walked
                .into_iter()
                .map(|mut a| {
                    for origin in &mut a.origins {
                        if let Origin::Vibe(i) = origin {
                            *i = kept[*i].expect("an unwritten card is kept");
                        }
                    }
                    a
                })
                .collect();
            item
        })
        .collect()
}

impl After {
    /// Whether the card replaces its item in `vibes`' walk, once an earlier card's change
    /// is accepted, rather than after `doctor`'s walk writes a line's change.
    pub(crate) fn walked(&self) -> bool {
        self.origins.iter().all(|o| matches!(o, Origin::Vibe(_)))
    }
}

/// How many of `items` are worth `doctor` offering `vibes` for.
pub fn pending(items: &[Item]) -> usize {
    items.iter().filter(|i| !i.quiet).count()
}

/// An item's change as a fix of the walk's, tied to `origin`; None for a card with no change.
fn fix(item: &Item, origin: Origin) -> Option<Fix> {
    Some(Fix {
        name: item.name.clone(),
        value: item.value.clone(),
        target: item.target.clone(),
        suggested: true,
        saving: None,
        margin: None,
        verb: "saves",
        share: None,
        what: String::new(),
        evidence: String::new(),
        how: item.how.clone()?,
        origins: vec![origin],
        covered_by: None,
        // Each item names its own setting and profile, so none shares a question.
        section: Section {
            kind: Kind::Setting,
            label: item.name.clone(),
            member: item.name.clone(),
            location: None,
        },
        profile: String::new(),
        removal: vec![],
        proof: None,
    })
}

/// The accepted changes each set of cards rebuilt in `vibes`' walk waits on, in order.
fn groups(items: &[Item]) -> Vec<Vec<Origin>> {
    let mut groups: Vec<Vec<Origin>> = vec![];
    for after in items.iter().flat_map(|i| &i.after).filter(|a| a.walked()) {
        if !groups.contains(&after.origins) {
            groups.push(after.origins.clone());
        }
    }
    groups
}

/// The walk's fixes once the cards rebuilt on `group` replace theirs, with each card in
/// `peers` standing in for itself rebuilt on it, as its next version. A version making its
/// card's own change keeps the card's place; any other is weighed after every card's own
/// change, which a card the walk doesn't rebuild offers whatever it accepts.
fn weigh(items: &[Item], base: &[Fix], group: &[Origin], peers: &[usize]) -> Vec<Fix> {
    let mut placed = vec![];
    let mut moved = vec![];
    for (index, item) in items.iter().enumerate() {
        let rebuilt = item
            .after
            .iter()
            .enumerate()
            .find(|(_, a)| a.walked() && a.origins == group);
        match rebuilt {
            Some((n, a)) => {
                if let Some(f) = fix(&a.item, Origin::Walked(index, n)) {
                    match a.item.how == item.how {
                        true => placed.push(f),
                        false => moved.push(f),
                    }
                }
            }
            None if peers.contains(&index) => {
                placed.extend(fix(item, Origin::Walked(index, item.after.len())));
            }
            None => placed.extend(
                base.iter()
                    .find(|f| f.origins == [Origin::Vibe(index)])
                    .cloned(),
            ),
        }
    }
    crate::doctor::fixes_from(placed.into_iter().chain(moved).collect())
}

/// The changes `items` name as the walk's fixes, each tied to its item. Two items that make
/// one edit share a fix, and the second of two values for one setting is left by hand.
/// A card that the walk rebuilds offers its own change, never weighed against the one of the
/// card it replaces.
pub fn fixes(items: &[Item]) -> Vec<Fix> {
    let base: Vec<Fix> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| fix(item, Origin::Vibe(index)))
        .collect();
    let mut fixes = crate::doctor::fixes_from(base.clone());
    // Cards rebuilt on the same accepted changes show together, so each group's changes are
    // weighed in place of the cards they replace: an identical edit shares its question, and
    // a clash leaves one by hand.
    for group in groups(items) {
        for weighed in weigh(items, &base, &group, &[]) {
            let (walked, kept): (Vec<Origin>, Vec<Origin>) = weighed
                .origins
                .iter()
                .partition(|o| matches!(o, Origin::Walked(..)));
            if walked.is_empty() {
                continue;
            }
            // A card it shares an edit with here may clash with a card it replaces, and is
            // then by hand on its own.
            match fixes
                .iter_mut()
                .find(|f| !kept.is_empty() && f.how == weighed.how)
            {
                Some(same) => same.origins.extend(walked),
                None => fixes.push(Fix {
                    origins: walked,
                    ..weighed
                }),
            }
        }
    }
    fixes
}

/// Give each card whose own change a group of rebuilt cards weighs differently, such as one
/// no longer clashing with a card they replace or now sharing a rebuilt card's edit, a
/// version of itself rebuilt on that group. The walk then offers it as weighed there once it
/// accepts the group's change, and as weighed alone when it declines or unchecks it.
pub fn peers(items: &mut [Item]) {
    let base: Vec<Fix> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| fix(item, Origin::Vibe(index)))
        .collect();
    let alone = crate::doctor::fixes_from(base.clone());
    let how = |fixes: &[Fix], origin: Origin| {
        fixes
            .iter()
            .find(|f| f.origins.contains(&origin))
            .map(|f| f.how.clone())
    };
    for group in groups(items) {
        let candidates: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| matches!(i.how, Some(How::Edit(_))))
            .filter(|(_, i)| !i.after.iter().any(|a| a.walked() && a.origins == group))
            .map(|(index, _)| index)
            .collect();
        let weighed = weigh(items, &base, &group, &candidates);
        for index in candidates {
            let next = Origin::Walked(index, items[index].after.len());
            if how(&alone, Origin::Vibe(index)) != how(&weighed, next) {
                let item = Item {
                    after: vec![],
                    ..items[index].clone()
                };
                items[index].after.push(After {
                    origins: group.clone(),
                    item: Box::new(item),
                });
            }
        }
    }
}

/// The host that owns `items`' changes, each checked against its file as it is now. `home`
/// and `monthly` are that host's.
pub fn owner(items: &[Item], home: Option<String>, monthly: crate::totals::Rate) -> Owner {
    Owner::new(fixes(items), vec![], home, monthly)
}

/// `items` with each change as the walk would offer it, for a host that only prints them.
/// Resolved on the host whose files they name, since a symlink there can make two files one.
pub fn resolved(mut items: Vec<Item>) -> Vec<Item> {
    let fixes = fixes(&items);
    for (index, item) in items.iter_mut().enumerate() {
        item.how = fixes
            .iter()
            .find(|f| f.origins.contains(&Origin::Vibe(index)))
            .map(|f| f.how.clone());
    }
    items
}

/// One host's advice.
pub struct Host<'a> {
    /// The host's name, when the run covers another host than this one.
    pub label: Option<&'a str>,
    /// Its cards, [`resolved`] on that host when no walk offers them.
    pub items: &'a [Item],
    /// Its items' changes checked against its files, which a walk offers; None off a
    /// terminal, where each change is only named.
    pub offers: Option<&'a Offers>,
    /// How its cards print: its paths from its own home.
    pub style: &'a Style,
}

/// The heading over the cards, counting the advice as `doctor`'s offer does: a card with
/// nothing to act on is shown and not counted.
fn title(hosts: &[Host<'_>], style: &Style) -> String {
    let count: usize = hosts.iter().map(|h| pending(h.items)).sum();
    let head = match count {
        0 => "token-max vibes: no advice for these settings.".to_string(),
        n => format!("token-max vibes: {}.", pieces(n)),
    };
    let mut text = style.spans(&[(&head, BOLD)], style.width, 0, None);
    if count > 0 {
        text += &style.dim(
            "None of it is measured, so none of it is a verdict. Each card names whose advice it is.",
        );
    }
    // Said once, as `doctor` does, for every extrapolated figure a card quotes.
    let extrapolated = hosts
        .iter()
        .flat_map(|h| h.items)
        .any(|i| crate::report::sampled(&i.text));
    if extrapolated {
        text += &style.dim(crate::report::TILDE);
    }
    text
}

/// An item's card, its counter `counter`, with `change` naming the edit it offers or the
/// step it leaves by hand.
fn card(item: &Item, counter: String, host: &Host<'_>, change: Option<String>) -> String {
    let mut rows = vec![];
    if let Some(label) = host.label {
        rows.push(("Host", label.to_string()));
    }
    if !item.what.is_empty() {
        rows.push(("What", item.what.clone()));
    }
    rows.push(("Advice", item.text.clone()));
    rows.push(("Source", item.sources.join(" ")));
    if let Some(change) = change {
        rows.push(("Change", change));
    }
    host.style.card(&Card {
        counter,
        name: &item.name,
        saving: None,
        no_saving: "not measured",
        value: item.value.clone(),
        standing: Standing::Advice,
        rows,
    })
}

/// A change as its card names it: the edit and its file, or the step by hand and why.
fn named(how: &How, style: &Style) -> String {
    match how {
        How::Edit(patch) => {
            let edits: Vec<String> = patch.edits.iter().map(|e| e.text(patch.harness)).collect();
            format!("{} in {}", edits.join(" and "), style.file(&patch.file))
        }
        How::Manual { step, reason } => crate::doctor::home_in(
            &format!("by hand, since {reason}: {step}"),
            style.home.as_deref(),
        ),
    }
}

/// Every host's cards as `vibes` prints them off a terminal, each change named and none made.
pub fn text(hosts: &[Host<'_>], style: &Style) -> String {
    let count: usize = hosts.iter().map(|h| h.items.len()).sum();
    let mut text = title(hosts, style);
    let mut n = 0;
    for host in hosts {
        for item in host.items {
            n += 1;
            let change = item.how.as_ref().map(|how| named(how, host.style));
            text += &format!("\n{}", card(item, format!("[{n}/{count}]"), host, change));
        }
    }
    text
}

/// Walk through every host's cards, asking about each change a card offers, and return each
/// host's answers. A card with no change is shown with no question. A quit, or end of input,
/// shows no more cards and declines what is left.
pub fn ask(
    hosts: &[Host<'_>],
    style: &Style,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<Vec<Selection>> {
    let count: usize = hosts.iter().map(|h| h.items.len()).sum();
    write!(output, "{}", title(hosts, style))?;
    let offered = hosts
        .iter()
        .any(|h| h.offers.is_some_and(|o| o.offered() > 0));
    if offered {
        write!(
            output,
            "{}",
            style.dim("Nothing is written until you confirm the list at the end.")
        )?;
    }
    let mut selections: Vec<Selection> = hosts.iter().map(|_| Selection::default()).collect();
    let mut n = 0;
    let mut going = true;
    for (host, selection) in hosts.iter().zip(&mut selections) {
        let Some(offers) = host.offers else { continue };
        // Each offer answered so far: two items can name one edit.
        let mut answered = vec![];
        // The items whose change was accepted, which a later card may be rebuilt on.
        let mut accepted: Vec<Origin> = vec![];
        for (index, item) in host.items.iter().enumerate() {
            n += 1;
            let rebuilt = item
                .after
                .iter()
                .enumerate()
                .filter(|(_, a)| a.walked())
                .find(|(_, a)| a.origins.iter().any(|o| accepted.contains(o)));
            let (item, origin) = match rebuilt {
                Some((k, after)) => (&*after.item, Origin::Walked(index, k)),
                None => (item, Origin::Vibe(index)),
            };
            // A card with nothing to act on, such as one leaving its change to `doctor`'s walk
            // of several hosts, asks nothing.
            let change = offers.change(origin).filter(|_| !item.quiet);
            let (offer, origins) = match change {
                Some(Change::Offer(offer, fix)) => (Some(offer), fix.origins.as_slice()),
                _ => (None, &[][..]),
            };
            if !going {
                continue;
            }
            let named = match &change {
                Some(Change::Offer(_, fix)) => Some(named(&fix.how, host.style)),
                Some(Change::ByHand(step)) => Some(step.to_string()),
                None => None,
            };
            write!(
                output,
                "\n{}",
                card(item, format!("[{n}/{count}]"), host, named)
            )?;
            let Some(offer) = offer else { continue };
            if answered.contains(&offer) {
                write!(
                    output,
                    "{}",
                    host.style.dim("The same edit as a card above.")
                )?;
                continue;
            }
            answered.push(offer);
            let answer =
                crate::doctor::answer(&host.style.prompt("Accept?", false), input, output)?;
            let yes = answer == Answer::Yes;
            if yes {
                accepted.extend(origins);
            }
            selection
                .apply(offers, Event::Choose { offer, yes })
                .expect("the walk answers only what it offers");
            going = answer != Answer::Quit;
        }
    }
    Ok(selections)
}

/// Ask, when `doctor`'s walk ends, whether to show the `count` pieces of advice `vibes` has.
pub fn offer(
    count: usize,
    style: &Style,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<bool> {
    let show = if count == 1 { "Show it?" } else { "Show them?" };
    crate::doctor::yes_or_no(&format!("{} {show}", hint(count)), style, input, output)
}

/// What `doctor` says of `vibes`' `count` pieces of advice, which it leaves out.
pub fn hint(count: usize) -> String {
    format!("token-max vibes has {}.", pieces(count))
}

/// `count` pieces of advice, as the heading and `doctor` both count them.
fn pieces(count: usize) -> String {
    format!(
        "{} of advice the transcripts can't price",
        crate::report::plural(count, "piece")
    )
}

#[cfg(test)]
mod test;
