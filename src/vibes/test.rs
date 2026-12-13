use super::*;
use crate::doctor::{Edit, Op, Patch};
use crate::test_support::Workspace;
use serde_json::json;

fn style(w: &Workspace) -> Style {
    Style {
        color: false,
        unicode: false,
        width: None,
        home: Some(w.home.to_string_lossy().into_owned()),
        host: None,
    }
}

/// A card with no change to make.
fn card(name: &str) -> Item {
    Item {
        name: name.into(),
        value: String::new(),
        target: String::new(),
        what: String::new(),
        text: format!("{name} is advised against."),
        sources: vec!["https://example.com/guide".into()],
        how: None,
        quiet: false,
        after: vec![],
        defers: None,
    }
}

/// A card that sets the timeout variables named, in the profile's settings.
fn cap(w: &Workspace, name: &str, variables: &[&str], value: &str) -> Item {
    let edits = variables
        .iter()
        .map(|variable| Edit {
            path: vec!["env".into(), variable.to_string()],
            value: json!(value),
            op: Op::Set,
        })
        .collect();
    Item {
        value: "10m -> 4m".into(),
        target: "4m".into(),
        what: "How long a foreground command may run.".into(),
        how: Some(How::Edit(Patch {
            file: w
                .claude
                .join("settings.json")
                .to_string_lossy()
                .into_owned(),
            harness: Harness::Claude,
            edits,
        })),
        ..card(name)
    }
}

#[test]
fn a_card_leaving_its_change_to_a_section_reads_as_asked_once_hosts_together_ask_it() {
    let w = Workspace::new();
    let fix = |usd: f64| Fix {
        saving: Some(usd),
        ..fixes(&[cap(&w, "Auto memory", &["A"], "1")]).remove(0)
    };
    // A host's card offers the change itself while its walk would not ask it.
    let deferring = |usd: f64, name: &str| {
        let fix = fix(usd);
        Item {
            defers: Some(Defers {
                joint: fix.joint(),
                total: Total::of(std::slice::from_ref(&fix)),
                asked: Some(Box::new(Item {
                    quiet: true,
                    ..card(&format!("{name}, asked"))
                })),
            }),
            ..cap(&w, name, &["A"], "1")
        }
    };
    let (mut here, mut there) = (
        vec![deferring(0.6, "here"), card("other")],
        vec![deferring(0.5, "there")],
    );
    // Alone, neither host's section is asked, so each keeps its own card.
    joined(&mut [&mut here]);
    assert_eq!(here[0].name, "here");
    // The walk's offers come from the cards before the join, as the coordinator builds them.
    let owner = Owner::new(fixes(&here), vec![], style(&w).home.clone(), 100.0.into());
    // Together they save $1.10, which the walk asks once across both hosts.
    joined(&mut [&mut here, &mut there]);
    assert_eq!(
        [&here[0].name, &here[1].name, &there[0].name],
        ["here, asked", "other", "there, asked"]
    );
    assert!(here[0].quiet && there[0].quiet);
    // The asked card is quiet, so the edit of the card it replaced is neither shown nor
    // written.
    let style = style(&w);
    let hosts = [Host {
        label: None,
        items: &here,
        offers: Some(owner.offers()),
        style: &style,
    }];
    let mut output = vec![];
    let selections = ask(&hosts, &style, &mut "y\ny\n".as_bytes(), &mut output).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(selections[0].events().is_empty(), "{output}");
    assert!(!output.contains("settings.json"), "{output}");
    // Joining again, as after a walk reads its advice anew, keeps them as they are.
    joined(&mut [&mut here, &mut there]);
    assert_eq!(here[0].name, "here, asked");
}

/// Walk `items` on this host with `answers` typed, returning what was printed and each
/// answer recorded.
fn walk(w: &Workspace, items: &[Item], answers: &str) -> (String, Vec<Event>, Owner) {
    let style = style(w);
    let owner = Owner::new(fixes(items), vec![], style.home.clone(), 100.0.into());
    let hosts = [Host {
        label: None,
        items,
        offers: Some(owner.offers()),
        style: &style,
    }];
    let mut output = vec![];
    let selections = ask(&hosts, &style, &mut answers.as_bytes(), &mut output).unwrap();
    let events = selections[0].events().to_vec();
    (String::from_utf8(output).unwrap(), events, owner)
}

const MAX: &str = "BASH_MAX_TIMEOUT_MS";
const DEFAULT: &str = "BASH_DEFAULT_TIMEOUT_MS";

#[test]
fn only_a_card_that_names_its_settings_asks_and_two_keys_are_one_confirmed_edit() {
    let w = Workspace::new();
    std::fs::write(w.claude.join("settings.json"), "{}\n").unwrap();
    let items = [
        card("Main-session effort"),
        cap(&w, "Bash timeout cap", &[MAX, DEFAULT], "240000"),
        card("Fable weekly use"),
    ];
    let (text, events, owner) = walk(&w, &items, "y\n");
    let shown = format!("~{0}.claude{0}settings.json", std::path::MAIN_SEPARATOR);
    // One question, for the one card with a change; the others end at their source.
    assert_eq!(text.matches("Accept? [y]es, [n]o, [q]uit:").count(), 1);
    assert!(
        text.starts_with("token-max vibes: 3 pieces of advice the transcripts can't price.\n  None of it is measured, so none of it is a verdict. Each card names whose advice it is.\n  Nothing is written until you confirm the list at the end.\n\n  [1/3] Main-session effort  not measured\n        Advice  Main-session effort is advised against.\n        Source  https://example.com/guide\n\n  [2/3] Bash timeout cap  not measured\n        10m -> 4m\n        What    How long a foreground command may run.\n"),
        "{text}"
    );
    assert!(
        text.contains(&format!("        Change  \"env\": {{\"BASH_MAX_TIMEOUT_MS\": \"240000\"}} and \"env\": {{\"BASH_DEFAULT_TIMEOUT_MS\": \"240000\"}} in {shown}\n  Accept? [y]es, [n]o, [q]uit: \n  [3/3] Fable weekly use  not measured\n")),
        "{text}"
    );
    // No card carries a verdict.
    assert!(!text.contains("Recommended") && !text.contains("Worth considering"));
    assert_eq!(
        events,
        [Event::Choose {
            offer: 0,
            yes: true
        }]
    );
    // The yes is one change to one file, though it writes two keys.
    let plan = owner.plan(&events).unwrap();
    let written = crate::doctor::write(&plan).unwrap();
    assert_eq!(written.len(), 1);
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(w.claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings, json!({"env": {MAX: "240000", DEFAULT: "240000"}}));
}

#[test]
fn a_card_rebuilt_on_an_accepted_change_replaces_its_card_in_the_walk() {
    let w = Workspace::new();
    std::fs::write(w.claude.join("settings.json"), "{}\n").unwrap();
    let set = |name: &str, key: &str, value: &str| Item {
        value: format!("none -> {value}"),
        how: Some(How::Edit(Patch {
            file: w
                .claude
                .join("settings.json")
                .to_string_lossy()
                .into_owned(),
            harness: Harness::Claude,
            edits: vec![Edit {
                path: vec![key.into()],
                value: json!(value),
                op: Op::Set,
            }],
        })),
        ..card(name)
    };
    let mut advisor = set("Advisor model", "advisorModel", "opus");
    // Unwritten by doctor, the rebuilt card waits for the walk.
    advisor.after.push(After {
        origins: vec![Origin::Vibe(0)],
        item: Box::new(set("Advisor model", "advisorModel", "fable")),
    });
    let items = settled(
        vec![
            set("Main-session default", "model", "claude-opus-5-5"),
            advisor,
        ],
        &[Origin::Check(0)],
    );
    assert_eq!(items[1].after.len(), 1);
    // Both changes are offered: the rebuilt one is not a clash with the one it replaces.
    // tests/cli.rs covers accepting both end to end.
    let (walked, events, owner) = walk(&w, &items, "n\ny\n");
    assert_eq!(walked.matches("Accept?").count(), 2, "{walked}");
    assert!(walked.contains("none -> opus\n"), "{walked}");
    assert!(!walked.contains("by hand"), "{walked}");
    crate::doctor::write(&owner.plan(&events).unwrap()).unwrap();
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(w.claude.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings, json!({"advisorModel": "opus"}));
    // Off a terminal, nothing is accepted, so the card stays as built.
    let style = style(&w);
    let hosts = [Host {
        label: None,
        items: &resolved(items.clone()),
        offers: None,
        style: &style,
    }];
    let text = text(&hosts, &style);
    assert!(
        text.contains("none -> opus") && !text.contains("fable"),
        "{text}"
    );
    // Another card keeping its own value for the setting makes the rebuilt one by hand;
    // one with the rebuilt card's value is by hand already, against the card replaced.
    for (value, by_hand) in [("opus", true), ("fable", false)] {
        let mut items = items.clone();
        items.push(set("Advisor model (other)", "advisorModel", value));
        std::fs::write(w.claude.join("settings.json"), "{}\n").unwrap();
        let (text, _, _) = walk(&w, &items, "y\nn\nn\n");
        let rebuilt = &text[text.find("[2/3]").unwrap()..text.find("[3/3]").unwrap()];
        assert_eq!(rebuilt.contains("by hand"), by_hand, "{text}");
        assert_eq!(text.matches("Accept?").count(), 2, "{text}");
    }
    // Two cards rebuilt on the same change are weighed together, not against the cards
    // they replace: they agree, so the second shares the first's question.
    let mut items = items.clone();
    items.push(items[1].clone());
    let (text, events, _) = walk(&w, &items, "y\ny\n");
    assert!(!text.contains("by hand"), "{text}");
    assert!(text.contains("The same edit as a card above."), "{text}");
    assert_eq!(text.matches("none -> fable").count(), 2, "{text}");
    assert_eq!(events.len(), 2);
}

#[test]
fn a_card_written_from_doctors_vibes_tab_is_gone_and_its_rebuilt_cards_apply() {
    let rebuilt = |name: &str, on: usize| After {
        origins: vec![Origin::Vibe(on)],
        item: Box::new(card(&format!("{name}, rebuilt"))),
    };
    let mut advisor = card("Advisor");
    advisor.after.push(rebuilt("Advisor", 0));
    let mut waiting = card("Waiting");
    waiting.after.push(rebuilt("Waiting", 3));
    let items = vec![card("Default"), advisor, waiting, card("Later")];
    let names = |items: &[Item]| items.iter().map(|i| i.name.clone()).collect::<Vec<_>>();
    // The default written, its card is gone and the advisor reads as built on it; the card
    // waiting on an unwritten one keeps it, renumbered past the card gone.
    let read = settled(items.clone(), &[Origin::Check(9), Origin::Vibe(0)]);
    assert_eq!(names(&read), ["Advisor, rebuilt", "Waiting", "Later"]);
    assert_eq!(read[1].after[0].origins, [Origin::Vibe(2)]);
    // A card written as rebuilt is gone too.
    let written = settled(items.clone(), &[Origin::Walked(1, 0), Origin::Vibe(0)]);
    assert_eq!(names(&written), ["Waiting", "Later"]);
    assert_eq!(written[0].after[0].origins, [Origin::Vibe(1)]);
    // A card whose rebuilt edit is written only as another card's shared one, with the
    // card it waits on unwritten, keeps its own advice and its wait.
    let shared = settled(items.clone(), &[Origin::Vibe(3), Origin::Walked(1, 0)]);
    assert_eq!(names(&shared), ["Default", "Advisor", "Waiting, rebuilt"]);
    assert_eq!(shared[1].after[0].origins, [Origin::Vibe(0)]);
    // A card waiting on one written only as rebuilt reads as built on it.
    let mut items = items;
    items[2].after[0].origins = vec![Origin::Vibe(1)];
    let written = settled(items, &[Origin::Walked(1, 0), Origin::Vibe(0)]);
    assert_eq!(names(&written), ["Waiting, rebuilt", "Later"]);
}

#[test]
fn a_quit_shows_no_more_cards_and_accepts_nothing_more() {
    let w = Workspace::new();
    std::fs::write(w.claude.join("settings.json"), "{}\n").unwrap();
    let other = w.home.join("other.json");
    std::fs::write(&other, "{}\n").unwrap();
    let mut second = cap(&w, "Second cap", &[MAX], "240000");
    if let Some(How::Edit(patch)) = &mut second.how {
        patch.file = other.to_string_lossy().into_owned();
    }
    let items = [
        cap(&w, "First cap", &[MAX], "240000"),
        second,
        card("Fable weekly use"),
    ];
    for (answers, shown, accepted) in [
        ("q\n", 1, vec![false]),
        // End of input is a quit.
        ("y\n", 2, vec![true, false]),
        ("n\ny\n", 3, vec![false, true]),
    ] {
        let (text, events, _) = walk(&w, &items, answers);
        assert_eq!(text.matches("not measured").count(), shown, "{answers:?}");
        let yes: Vec<bool> = events
            .iter()
            .map(|e| matches!(e, Event::Choose { yes: true, .. }))
            .collect();
        assert_eq!(yes, accepted, "{answers:?}");
    }
}

#[test]
fn cards_that_share_an_edit_ask_once_and_a_clashing_or_unwritable_one_is_by_hand() {
    let w = Workspace::new();
    std::fs::write(w.claude.join("settings.json"), "{}\n").unwrap();
    let items = [
        cap(&w, "Cap", &[MAX], "240000"),
        cap(&w, "Same cap", &[MAX], "240000"),
        cap(&w, "Other cap", &[MAX], "3300000"),
    ];
    let (text, events, _) = walk(&w, &items, "y\n");
    assert_eq!(text.matches("Accept?").count(), 1, "{text}");
    let shown = format!("~{0}.claude{0}settings.json", std::path::MAIN_SEPARATOR);
    assert!(
        text.contains(&format!("in {shown}\n  The same edit as a card above.\n")),
        "{text}"
    );
    assert!(
        text.contains(&format!("        Change  by hand, since Cap wants a different value for the same setting: in {shown}, set \"env\": {{\"BASH_MAX_TIMEOUT_MS\": \"3300000\"}}\n")),
        "{text}"
    );
    assert_eq!(events.len(), 1);
    // Off a terminal the same changes are named, and nothing is asked or read.
    let style = style(&w);
    // Resolved where the files are, as each host does before it prints or sends them.
    let items = resolved(items.to_vec());
    let hosts = [Host {
        label: Some("devbox"),
        items: &items,
        offers: None,
        style: &style,
    }];
    let printed = super::text(&hosts, &style);
    assert!(!printed.contains("Accept?") && !printed.contains("Nothing is written"));
    assert_eq!(printed.matches("        Host    devbox\n").count(), 3);
    assert_eq!(
        printed
            .matches(&format!(
                "        Change  \"env\": {{\"BASH_MAX_TIMEOUT_MS\": \"240000\"}} in {shown}\n"
            ))
            .count(),
        2,
        "{printed}"
    );
    assert!(
        printed.contains("        Change  by hand, since Cap wants"),
        "{printed}"
    );
    // A file that cannot take the edit leaves the walk a step by hand, with no question.
    std::fs::write(w.claude.join("settings.json"), "not json").unwrap();
    let (text, events, _) = walk(&w, &items[..1], "y\n");
    assert!(text.contains("        Change  by hand, since "), "{text}");
    assert!(!text.contains("Accept?") && !text.contains("Nothing is written"));
    assert_eq!(events, []);
}

#[test]
fn an_extrapolated_figure_on_a_card_states_its_assumption_once() {
    let w = Workspace::new();
    let style = style(&w);
    let print = |items: &[Item]| {
        let hosts = [Host {
            label: None,
            items,
            offers: None,
            style: &style,
        }];
        text(&hosts, &style)
    };
    const ASSUMED: &str = "assuming they resemble each other";
    // A path under ~ is no figure.
    let exact = Item {
        text: "It cost $2.00, set in ~/.claude/settings.json.".into(),
        ..card("Exact")
    };
    assert!(!print(std::slice::from_ref(&exact)).contains(ASSUMED));
    let sampled = Item {
        text: "It cost ~$2.00 \u{b1} $0.50.".into(),
        ..card("Sampled")
    };
    let printed = print(&[exact.clone(), sampled.clone(), sampled]);
    assert_eq!(printed.matches(ASSUMED).count(), 1, "{printed}");
    // A figure under a cent, or a negative one, is marked the same way.
    for figure in ["~<$0.01", "~-$2.00", "~-<$0.01"] {
        let small = Item {
            text: format!("It cost {figure}, margin unknown."),
            ..card("Small")
        };
        assert!(print(&[exact.clone(), small]).contains(ASSUMED), "{figure}");
    }
}

#[test]
fn nothing_to_advise_says_so_and_quiet_cards_are_not_worth_an_offer() {
    let w = Workspace::new();
    let style = style(&w);
    assert_eq!(
        super::text(&[], &style),
        "token-max vibes: no advice for these settings.\n"
    );
    let quiet = Item {
        quiet: true,
        ..card("Bash timeout cap")
    };
    assert_eq!(pending(&[quiet, card("Fable weekly use")]), 1);
    assert_eq!(
        hint(1),
        "token-max vibes has 1 piece of advice the transcripts can't price."
    );
    let mut output = vec![];
    // End of input is a no.
    assert!(!offer(2, &style, &mut "".as_bytes(), &mut output).unwrap());
    assert!(offer(2, &style, &mut "yes\n".as_bytes(), &mut output).unwrap());
    assert!(
        String::from_utf8(output).unwrap().starts_with(
            "\n  token-max vibes has 2 pieces of advice the transcripts can't price. Show them? [y]es, [n]o: "
        )
    );
}

/// A card that sets `key` to `value` in the profile's settings.
fn setting(w: &Workspace, name: &str, key: &str, value: &str) -> Item {
    Item {
        value: format!("none -> {value}"),
        how: Some(How::Edit(Patch {
            file: w
                .claude
                .join("settings.json")
                .to_string_lossy()
                .into_owned(),
            harness: Harness::Claude,
            edits: vec![Edit {
                path: vec![key.into()],
                value: json!(value),
                op: Op::Set,
            }],
        })),
        ..card(name)
    }
}

/// A Main-session default card, an advisor card setting `opus` that accepting it rebuilds
/// as `rebuilt`, and another card setting the advisor to `other`, which clashes with `opus`.
fn clashing(w: &Workspace, rebuilt: Item, other: &str) -> Vec<Item> {
    let mut advisor = setting(w, "Advisor model", "advisorModel", "opus");
    advisor.after.push(After {
        origins: vec![Origin::Vibe(0)],
        item: Box::new(rebuilt),
    });
    let mut items = vec![
        setting(w, "Main-session default", "model", "claude-opus-5-5"),
        advisor,
        setting(w, "Advisor model (other)", "advisorModel", other),
    ];
    peers(&mut items);
    items
}

/// The settings file's contents.
fn settings(w: &Workspace) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(w.claude.join("settings.json")).unwrap()).unwrap()
}

#[test]
fn a_card_its_rebuilt_peer_stops_clashing_with_is_offered_only_once_that_change_is_accepted() {
    let w = Workspace::new();
    let reset = || std::fs::write(w.claude.join("settings.json"), "{}\n").unwrap();
    // Accepting the default leaves the advisor card nothing to set, so the other card no
    // longer clashes with it.
    let none = card("Advisor model");
    let items = clashing(&w, none.clone(), "sonnet");
    // The other card gets a version of itself on the default's change; nothing else does.
    let [peer] = items[2].after.as_slice() else {
        panic!("{:#?}", items[2].after)
    };
    assert_eq!(peer.origins, [Origin::Vibe(0)]);
    assert_eq!(
        *peer.item,
        Item {
            after: vec![],
            ..items[2].clone()
        }
    );
    assert!(items[0].after.is_empty());
    assert_eq!(items[1].after.len(), 1);
    // Accepted, the other card is offered and written.
    reset();
    let (text, events, owner) = walk(&w, &items, "y\ny\n");
    assert_eq!(text.matches("Accept?").count(), 2, "{text}");
    assert!(!text.contains("by hand"), "{text}");
    crate::doctor::write(&owner.plan(&events).unwrap()).unwrap();
    assert_eq!(
        settings(&w),
        json!({"model": "claude-opus-5-5", "advisorModel": "sonnet"})
    );
    // Declined, the advisor card keeps its offer and the other card stays by hand.
    reset();
    let (text, events, owner) = walk(&w, &items, "n\ny\n");
    assert_eq!(text.matches("Accept?").count(), 2, "{text}");
    let other = &text[text.find("[3/3]").unwrap()..];
    assert!(
        other.contains("by hand, since Advisor model wants"),
        "{text}"
    );
    crate::doctor::write(&owner.plan(&events).unwrap()).unwrap();
    assert_eq!(settings(&w), json!({"advisorModel": "opus"}));

    // With the rebuilt card setting the other card's value, the two make one edit: offered
    // once the default is accepted, as the same edit, and by hand when it is declined.
    let fable = setting(&w, "Advisor model", "advisorModel", "fable");
    let items = clashing(&w, fable, "fable");
    assert_eq!(items[2].after.len(), 1);
    reset();
    let (text, events, owner) = walk(&w, &items, "y\ny\n");
    assert!(text.contains("The same edit as a card above."), "{text}");
    assert!(!text.contains("by hand"), "{text}");
    crate::doctor::write(&owner.plan(&events).unwrap()).unwrap();
    assert_eq!(
        settings(&w),
        json!({"model": "claude-opus-5-5", "advisorModel": "fable"})
    );
    reset();
    let (text, _, _) = walk(&w, &items, "n\nn\n");
    assert!(
        text[text.find("[3/3]").unwrap()..].contains("by hand"),
        "{text}"
    );

    // A rebuilt card still clashing yields to the card it clashes with, which is offered
    // once the change is accepted, as a card the walk doesn't rebuild offers its change.
    let fable = setting(&w, "Advisor model", "advisorModel", "fable");
    let items = clashing(&w, fable, "sonnet");
    assert_eq!(items[2].after.len(), 1);
    reset();
    let (text, events, owner) = walk(
        &w, &items, "y
y
",
    );
    let rebuilt = &text[text.find("[2/3]").unwrap()..text.find("[3/3]").unwrap()];
    assert!(
        rebuilt.contains("by hand, since Advisor model (other) wants"),
        "{text}"
    );
    crate::doctor::write(&owner.plan(&events).unwrap()).unwrap();
    assert_eq!(
        settings(&w),
        json!({"model": "claude-opus-5-5", "advisorModel": "sonnet"})
    );

    // Written from doctor's Vibes tab, the default's change leaves the other card as it is,
    // keeping a version it waits on another card for.
    let mut items = clashing(&w, card("Advisor model"), "sonnet");
    let other = Item {
        after: vec![],
        ..items[2].clone()
    };
    let rebuilt = After {
        origins: vec![Origin::Vibe(1)],
        item: Box::new(card("Advisor model (other), rebuilt")),
    };
    items[2].after.push(rebuilt.clone());
    let left = settled(items, &[Origin::Vibe(0)]);
    // The written card is gone, so the one waited on is now first.
    let rebuilt = After {
        origins: vec![Origin::Vibe(0)],
        ..rebuilt
    };
    assert_eq!(
        left[1],
        Item {
            after: vec![rebuilt],
            ..other
        }
    );

    // A card whose clash the change leaves as it was, against a rebuilt card making the
    // same change as the one it replaces, gets no version of its own.
    let opus = Item {
        text: "Rebuilt.".into(),
        ..setting(&w, "Advisor model", "advisorModel", "opus")
    };
    let items = clashing(&w, opus, "sonnet");
    assert!(items[2].after.is_empty(), "{:#?}", items[2].after);
}

#[test]
fn the_vibes_tab_offers_a_peer_only_while_the_change_it_waits_on_is_checked() {
    let w = Workspace::new();
    for (rebuilt, other) in [
        (card("Advisor model"), "sonnet"),
        (
            setting(&w, "Advisor model", "advisorModel", "fable"),
            "fable",
        ),
    ] {
        std::fs::write(w.claude.join("settings.json"), "{}\n").unwrap();
        let items = clashing(&w, rebuilt, other);
        let owner = super::owner(&items, None, 100.0.into());
        let offers = owner.offers();
        let mut rows: Vec<crate::tui::VibeRow> = items
            .iter()
            .enumerate()
            .map(|(i, item)| crate::tui::vibe_row(0, None, i, item, Some(offers), None))
            .collect();
        // Unchecked, the other card shows as read, by hand against the advisor's opus, and
        // says so.
        crate::tui::resolve_vibes(&mut rows);
        assert_eq!(rows[2].shown, 0);
        assert_eq!(rows[2].offer(), None, "{other}");
        assert!(
            matches!(&rows[2].item().how, Some(How::Manual { reason, .. })
                if reason.starts_with("Advisor model wants")),
            "{:?}",
            rows[2].item().how
        );
        // Checking the default shows its version, offered; checking it too writes it.
        rows[0].checked = true;
        crate::tui::resolve_vibes(&mut rows);
        assert_eq!(rows[2].shown, 1);
        assert!(rows[2].offer().is_some(), "{other}");
        rows[2].checked = true;
        crate::tui::resolve_vibes(&mut rows);
        assert!(rows[2].checked);
        let events = crate::tui::vibes_events_from(&rows, 1);
        crate::doctor::write(&owner.plan(&events[0]).unwrap()).unwrap();
        assert_eq!(
            settings(&w),
            json!({"model": "claude-opus-5-5", "advisorModel": other})
        );
        // Unchecking the default puts the card back as read, unchecked and by hand.
        rows[0].checked = false;
        crate::tui::resolve_vibes(&mut rows);
        assert_eq!((rows[2].shown, rows[2].checked), (0, false));
        assert_eq!(rows[2].offer(), None);
    }
}
