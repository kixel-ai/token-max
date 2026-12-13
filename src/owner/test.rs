use super::*;
use crate::doctor::{How, advisor_how, subagent_effort_how};
use crate::test_support::{make_profile, make_t3_profile};

#[test]
fn only_the_users_exact_setting_is_editable_even_when_two_owners_print_alike() {
    let p = make_profile("native", "/home/a (work)/.claude");
    let file = &p.settings_file;
    let user = SettingOwner::key(file, "advisorModel").with(Note::Default);
    let lookalike = SettingOwner::key(file, "advisorModel (default)");
    assert_eq!(user.to_string(), lookalike.to_string());
    let How::Edit(patch) = advisor_how(&user, "opus", &p) else {
        panic!("user setting")
    };
    assert_eq!(&patch.file, file);
    for owner in [
        lookalike,
        SettingOwner::file(user.to_string()),
        SettingOwner::key("/etc/claude-code/managed-settings.json", "advisorModel"),
        SettingOwner::key("/project/.claude/settings.json", "advisorModel"),
    ] {
        assert!(
            matches!(advisor_how(&owner, "opus", &p), How::Manual { .. }),
            "{owner:?}"
        );
    }

    let t3 = make_t3_profile("agent", "/home/a (work)/.claude");
    let variable = "CLAUDE_CODE_SUBAGENT_EFFORT";
    let shell = SettingOwner::env(variable).with(Note::InvalidDefault);
    let instance = SettingOwner::instance_env("/t3/settings.json", "a.b", variable);
    let manual = |owner| {
        let How::Manual { step, reason } = subagent_effort_how(owner, &t3, "high") else {
            panic!("not a user setting")
        };
        (step, reason)
    };
    assert!(
        manual(&shell)
            .1
            .contains("the CLAUDE_CODE_SUBAGENT_EFFORT environment variable")
    );
    let (step, reason) = manual(&instance);
    assert_eq!(
        step,
        "set the CLAUDE_CODE_SUBAGENT_EFFORT entry in /t3/settings.json:providerInstances.a.b.environment to high"
    );
    assert!(reason.starts_with("T3 sets it"));
    let key = SettingOwner::key(file, format!("env.{variable}"));
    assert!(matches!(
        subagent_effort_how(&key, &t3, "high"),
        How::Edit(_)
    ));
}
