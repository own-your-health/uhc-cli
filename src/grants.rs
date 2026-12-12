//! A profile's grants (medical-common DESIGN §1.1): one per member the
//! member site has shown the profile, each with the household's own label
//! for that member, set by `uhc patients label`. The first name the site
//! shows is the member's `name`, never a label (§1.3), so a member has a
//! label only once the household gives it one.
//!
//! Grants live in the profile's settings in uhc's config, which
//! `ConfigStore::update` writes owner-only and atomically: the labels name the
//! household's members.

use pk_cli_config::profile::StoredProfile;
use pk_cli_config::ConfigStore;
use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::app::Config;
use crate::model::ORGANIZATION;

/// A profile's settings in uhc's config.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<Grant>,
    /// Keys this release does not know, kept through a rewrite: a site read
    /// writes the settings without being asked, so a newer release's keys
    /// must survive an older one.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A member the profile's sign-in sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub organization: String,
    /// The member's `PatientContext.id`.
    pub patient: String,
    /// The household's own name for the member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Whether two labels, or a label and a typed `--patient`, are the same:
/// case-insensitive in any script, not only ASCII.
pub fn same(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

impl Settings {
    /// The household's label for `patient`, if it has one.
    pub fn label(&self, patient: &str) -> Option<&str> {
        self.grants
            .iter()
            .find(|g| g.patient == patient)
            .and_then(|g| g.label.as_deref())
    }

    /// Add a grant for each of `patients` not held yet; whether one was.
    pub fn record<'a>(&mut self, patients: impl IntoIterator<Item = &'a str>) -> bool {
        let mut added = false;
        for p in patients {
            if !self.grants.iter().any(|g| g.patient == p) {
                self.grants.push(Grant {
                    organization: ORGANIZATION.into(),
                    patient: p.to_string(),
                    label: None,
                    extra: Map::new(),
                });
                added = true;
            }
        }
        added
    }

    /// The grant `q` names: a member's id, or its label in any case.
    pub fn find(&self, q: &str) -> Option<usize> {
        let q = q.trim();
        self.grants.iter().position(|g| g.patient == q).or_else(|| {
            self.grants
                .iter()
                .position(|g| g.label.as_deref().is_some_and(|l| same(l, q)))
        })
    }

    /// Give grant `i` the label `who`, or clear it with `None`; whether that
    /// changed it. A label is unique within the profile and never equal to a
    /// member's id, so `--patient` is never ambiguous (DESIGN §1).
    pub fn set_label(&mut self, i: usize, who: Option<&str>) -> Result<bool, CliError> {
        let who = match who {
            None => None,
            Some(w) => Some(valid_label(w)?),
        };
        if let Some(w) = &who {
            if self.grants.iter().any(|g| same(&g.patient, w)) {
                return Err(CliError::Usage("a label cannot be a member's id".into()));
            }
            let taken = self
                .grants
                .iter()
                .enumerate()
                .any(|(j, g)| j != i && g.label.as_deref().is_some_and(|l| same(l, w)));
            if taken {
                return Err(CliError::Usage("another member of the profile has that label".into()));
            }
        }
        let changed = self.grants[i].label != who;
        self.grants[i].label = who;
        Ok(changed)
    }
}

/// `who` as a label: trimmed, not empty, one line of printable text.
fn valid_label(who: &str) -> Result<String, CliError> {
    let who = who.trim();
    if who.is_empty() {
        return Err(CliError::Usage("the label is empty".into()));
    }
    if who.chars().any(char::is_control) {
        return Err(CliError::Usage(
            "a label is one line of text, with no control characters".into(),
        ));
    }
    Ok(who.to_string())
}

/// `profile`'s settings in uhc's config.
pub fn load(store: &ConfigStore, profile: &StoredProfile) -> Result<Settings, CliError> {
    let profiles = store.load::<Config>()?.profiles;
    profiles.settings(&profiles.holder(profile)?)
}

/// Change `profile`'s settings in one locked read-modify-write
/// (`ConfigStore::update`), so a change another run of uhc makes meanwhile
/// is kept. A rename meanwhile is followed. Nothing is written when `change`
/// fails or changes nothing, or when the profile is no longer configured.
pub fn update<R>(
    store: &ConfigStore,
    profile: &StoredProfile,
    change: impl FnOnce(&mut Settings) -> Result<R, CliError>,
) -> Result<R, CliError> {
    store.update(|config: &mut Config| {
        let name = config.profiles.holder(profile)?;
        let mut settings: Settings = config.profiles.settings(&name)?;
        let done = change(&mut settings)?;
        config.profiles.set_settings(&name, &settings)?;
        Ok(done)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three() -> Settings {
        let mut s = Settings::default();
        assert!(s.record(["ma", "mb", "mc"]));
        assert!(!s.record(["mb"]), "held already");
        s
    }

    #[test]
    fn a_member_is_found_by_id_or_label_and_labels_stay_unique() {
        let mut s = three();
        assert_eq!(s.find("mb"), Some(1));
        assert_eq!(s.find("Robin"), None);
        assert!(s.set_label(1, Some("  Robin ")).unwrap());
        assert_eq!(s.label("mb"), Some("Robin"));
        assert_eq!(s.find("robin"), Some(1));
        assert!(
            !s.set_label(1, Some("Robin")).unwrap(),
            "the same label changes nothing"
        );
        assert!(
            s.set_label(0, Some("ROBIN")).is_err(),
            "another member's label, in any case"
        );
        assert!(s.set_label(0, Some("mc")).is_err(), "a member's id");
        assert!(s.set_label(0, Some(" ")).is_err());
        assert!(s.set_label(0, Some("a\nb")).is_err());
        assert!(
            s.set_label(1, Some("Robin Two")).unwrap(),
            "a new label replaces the old"
        );
        assert!(s.set_label(1, None).unwrap());
        assert!(
            !s.set_label(1, None).unwrap(),
            "clearing an unset label changes nothing"
        );
        assert_eq!(s.label("mb"), None);
    }

    #[test]
    fn labels_match_in_any_case_in_any_script() {
        let mut s = three();
        assert!(s.set_label(0, Some("Élodie")).unwrap());
        assert_eq!(s.find("élodie"), Some(0));
        assert_eq!(s.find("ÉLODIE"), Some(0));
        assert!(
            s.set_label(1, Some("ÉLODIE")).is_err(),
            "the same label in another case"
        );
        assert!(
            s.set_label(1, Some("Elodie")).unwrap(),
            "an unaccented name is another label"
        );
    }

    #[test]
    fn keys_this_release_does_not_know_survive_a_rewrite() {
        let v = serde_json::json!({
            "grants": [{"organization": "uhc", "patient": "ma", "label": "Kit", "since": "later"}],
            "index": 2
        });
        let mut s: Settings = serde_json::from_value(v.clone()).unwrap();
        assert!(!s.record(["ma"]));
        assert_eq!(serde_json::to_value(&s).unwrap(), v);
        assert!(s.record(["mb"]));
        let out = serde_json::to_value(&s).unwrap();
        assert_eq!(out["index"], 2);
        assert_eq!(out["grants"][0]["since"], "later");
    }

    #[test]
    fn a_rewrite_keeps_the_configs_other_keys() {
        let dir = std::env::temp_dir().join(format!("uhc-grants-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"format": 3, "import_dir": "/x", "profiles": {"adult1": {"theme": "dark"}, "adult2": {"k": 1}}}"#,
        )
        .unwrap();
        let store = ConfigStore::new("uhc").with_override(Some(&path)).with_lock_dir(&dir);
        let stored = |name: &str| {
            let name = pk_cli_config::profile::ProfileName::parse(name).unwrap();
            store.load::<Config>().unwrap().profiles.stored(&name).unwrap()
        };
        let adult1 = stored("adult1");
        assert!(update(&store, &adult1, |s| Ok(s.record(["ma"]))).unwrap());
        let gone = {
            let gone = stored("adult2");
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, text.replace("adult2", "adult4")).unwrap();
            gone
        };
        assert!(update(&store, &gone, |s| Ok(s.record(["mz"]))).is_err());
        assert_eq!(load(&store, &adult1).unwrap().grants.len(), 1);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["format"], 3);
        assert_eq!(v["import_dir"], "/x");
        assert_eq!(v["profiles"]["adult1"]["theme"], "dark");
        assert_eq!(v["profiles"]["adult1"]["grants"][0]["patient"], "ma");
        assert_eq!(v["profiles"]["adult4"], serde_json::json!({"k": 1}));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A site read records its members for the profile it started as: under
    /// the new name after a rename, and not at all for a profile added
    /// again under the same name.
    #[test]
    fn members_go_to_the_profile_the_read_started_as() {
        let dir = std::env::temp_dir().join(format!("uhc-grants-holder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"profiles": {"adult1": {}}}"#).unwrap();
        let store = ConfigStore::new("uhc").with_override(Some(&path)).with_lock_dir(&dir);
        let name = |n: &str| pk_cli_config::profile::ProfileName::parse(n).unwrap();
        let stored = |n: &str| store.load::<Config>().unwrap().profiles.stored(&name(n)).unwrap();

        let reading = stored("adult1");
        store
            .update(|c: &mut Config| c.profiles.rename(&name("adult1"), &name("home")))
            .unwrap();
        assert!(update(&store, &reading, |s| Ok(s.record(["ma"]))).unwrap());
        assert_eq!(load(&store, &stored("home")).unwrap().grants[0].patient, "ma");

        let reading = stored("home");
        store
            .update(|c: &mut Config| {
                assert!(c.profiles.remove(&name("home")) && c.profiles.add(name("home")));
                Ok(())
            })
            .unwrap();
        assert!(update(&store, &reading, |s| Ok(s.record(["mb"]))).is_err());
        assert!(load(&store, &stored("home")).unwrap().grants.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_read_and_write_as_grants() {
        let mut s = three();
        s.set_label(2, Some("Kit")).unwrap();
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(
            v["grants"][2],
            serde_json::json!({"organization": "uhc", "patient": "mc", "label": "Kit"})
        );
        assert!(v["grants"][0].get("label").is_none());
        assert_eq!(serde_json::from_value::<Settings>(v).unwrap(), s);
        assert_eq!(
            serde_json::to_value(Settings::default()).unwrap(),
            serde_json::json!({})
        );
    }
}
