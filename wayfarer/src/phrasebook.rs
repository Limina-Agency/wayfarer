//! Guidance text in the languages of `locales/*.json`.
//!
//! Every sentence a maneuver says is a template in a language file, keyed by
//! a [`Phrase`]: `"turn.left.onto": "Turn left onto {road}"`. The engine fills
//! the template's `{placeholders}`; the grammar around them is the
//! language's own. A language is one JSON file in `wayfarer/locales/` and
//! one line in [`LANGUAGE_FILES`] (`docs/guidance-languages.md`). English is
//! the default and the fallback.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

/// The language files, by language tag (BCP 47 primary language subtag),
/// English first. A file in `locales/` that is not listed here fails the
/// tests.
const LANGUAGE_FILES: &[(&str, &str)] = &[
    ("en", include_str!("../locales/en.json")),
    ("cs", include_str!("../locales/cs.json")),
    ("de", include_str!("../locales/de.json")),
    ("es", include_str!("../locales/es.json")),
    ("fr", include_str!("../locales/fr.json")),
    ("it", include_str!("../locales/it.json")),
    ("nl", include_str!("../locales/nl.json")),
    ("pl", include_str!("../locales/pl.json")),
    ("pt", include_str!("../locales/pt.json")),
    ("ru", include_str!("../locales/ru.json")),
    ("uk", include_str!("../locales/uk.json")),
];

macro_rules! phrases {
    ($($variant:ident = $key:literal [$($placeholder:literal),*],)*) => {
        /// A sentence (or part of one) guidance says, by its key in the
        /// language files.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Phrase {
            $($variant,)*
        }

        /// Each phrase's key and the placeholders its template must use,
        /// in [`Phrase`] order.
        const PHRASES: &[(Phrase, &str, &[&str])] = &[
            $((Phrase::$variant, $key, &[$($placeholder),*]),)*
        ];
    };
}

phrases! {
    Start = "start" [],
    StartOnto = "start.onto" ["road"],
    Continue = "continue" [],
    ContinueOnto = "continue.onto" ["road"],
    TurnLeft = "turn.left" [],
    TurnLeftOnto = "turn.left.onto" ["road"],
    TurnRight = "turn.right" [],
    TurnRightOnto = "turn.right.onto" ["road"],
    TurnSlightLeft = "turn.slight_left" [],
    TurnSlightLeftOnto = "turn.slight_left.onto" ["road"],
    TurnSlightRight = "turn.slight_right" [],
    TurnSlightRightOnto = "turn.slight_right.onto" ["road"],
    TurnSharpLeft = "turn.sharp_left" [],
    TurnSharpLeftOnto = "turn.sharp_left.onto" ["road"],
    TurnSharpRight = "turn.sharp_right" [],
    TurnSharpRightOnto = "turn.sharp_right.onto" ["road"],
    UTurn = "uturn" [],
    UTurnOnto = "uturn.onto" ["road"],
    KeepLeft = "keep.left" [],
    KeepLeftOnto = "keep.left.onto" ["road"],
    KeepRight = "keep.right" [],
    KeepRightOnto = "keep.right.onto" ["road"],
    ForkLeft = "fork.left" [],
    ForkLeftOnto = "fork.left.onto" ["road"],
    ForkRight = "fork.right" [],
    ForkRightOnto = "fork.right.onto" ["road"],
    Merge = "merge" [],
    MergeOnto = "merge.onto" ["road"],
    Roundabout = "roundabout" [],
    RoundaboutOnto = "roundabout.onto" ["road"],
    RoundaboutExit = "roundabout.exit" ["exit"],
    RoundaboutExitOnto = "roundabout.exit.onto" ["exit", "road"],
    UnnamedRoad = "unnamed_road" [],
    Ramp = "ramp" [],
    RampOnto = "ramp.onto" ["road"],
    Exit = "exit" ["exit"],
    ExitOnto = "exit.onto" ["exit", "road"],
    Ferry = "ferry" [],
    FerryNamed = "ferry.named" ["road"],
    Toward = "toward" ["instruction", "toward"],
    Via = "via" ["instruction", "via"],
    Hazard = "hazard" [],
    HazardOn = "hazard.on" ["road"],
    Waypoint = "waypoint" ["number"],
    Destination = "destination" [],
    ConnectorFromOrigin = "connector.from_origin" [],
    ConnectorToDestination = "connector.to_destination" [],
    ConnectorEndpoint = "connector.endpoint" [],
    ConnectorRoadEntry = "connector.road_entry" [],
    ConnectorBypass = "connector.bypass" [],
    RoadFragment = "road_fragment" [],
    OpenGround = "open_ground" [],
    OpenGroundDistance = "open_ground.distance" ["distance"],
    OpenGroundHeading = "open_ground.heading" ["heading"],
    Direct = "direct" ["distance"],
    DirectHeading = "direct.heading" ["heading", "distance"],
    AccessDepart = "access.depart" ["distance"],
    AccessDepartHeading = "access.depart.heading" ["heading", "distance"],
    AccessDepartRoad = "access.depart.road" ["distance", "road"],
    AccessDepartRoadHeading = "access.depart.road.heading" ["heading", "distance", "road"],
    AccessArrive = "access.arrive" ["distance"],
    AccessArriveHeading = "access.arrive.heading" ["heading", "distance"],
    AccessArriveRoad = "access.arrive.road" ["road", "distance"],
    AccessArriveRoadHeading = "access.arrive.road.heading" ["road", "heading", "distance"],
    AccessConcise = "access.concise" [],
    AccessConciseHeading = "access.concise.heading" ["heading"],
    HeadingN = "heading.n" [],
    HeadingNe = "heading.ne" [],
    HeadingE = "heading.e" [],
    HeadingSe = "heading.se" [],
    HeadingS = "heading.s" [],
    HeadingSw = "heading.sw" [],
    HeadingW = "heading.w" [],
    HeadingNw = "heading.nw" [],
}

/// A language guidance text can be written in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuidanceLanguage {
    /// The language's tag, as `RouteOptions::language` takes it (`"pl"`).
    pub tag: &'static str,
    /// Its name in the language itself (`"Polski"`).
    pub name: &'static str,
    /// Its name in English (`"Polish"`).
    pub english_name: &'static str,
}

/// The languages guidance text can be written in, English first.
pub fn guidance_languages() -> Vec<GuidanceLanguage> {
    PHRASEBOOKS
        .iter()
        .map(|phrasebook| GuidanceLanguage {
            tag: phrasebook.tag,
            name: &phrasebook.name,
            english_name: &phrasebook.english_name,
        })
        .collect()
}

/// The language guidance text is written in for the language tag `tag`
/// (`"pl"`, `"pl-PL"`, `"pt_BR"`; any case): the language of its primary
/// subtag. None when there is no such language (guidance is then English).
pub fn guidance_language(tag: &str) -> Option<&'static str> {
    find(tag).map(|phrasebook| phrasebook.tag)
}

/// The phrases of one language.
#[derive(Debug)]
pub(crate) struct Phrasebook {
    tag: &'static str,
    name: String,
    english_name: String,
    /// The templates, in [`Phrase`] order.
    templates: Vec<String>,
}

static PHRASEBOOKS: LazyLock<Vec<Phrasebook>> = LazyLock::new(|| {
    LANGUAGE_FILES
        .iter()
        .map(|(tag, json)| {
            Phrasebook::parse(tag, json)
                .unwrap_or_else(|error| panic!("locales/{tag}.json: {error}"))
        })
        .collect()
});

fn find(tag: &str) -> Option<&'static Phrasebook> {
    let primary = tag
        .trim()
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    PHRASEBOOKS
        .iter()
        .find(|phrasebook| phrasebook.tag == primary)
}

impl Phrasebook {
    /// English, the default.
    pub(crate) fn english() -> &'static Self {
        &PHRASEBOOKS[0]
    }

    /// The phrasebook of the language tag `language` ([`guidance_language`]),
    /// English when there is none or no such language.
    pub(crate) fn for_language(language: Option<&str>) -> &'static Self {
        language.and_then(find).unwrap_or_else(Self::english)
    }

    /// Reads a language file: every phrase, each template with exactly its
    /// phrase's placeholders, and nothing else.
    fn parse(tag: &'static str, json: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct File {
            name: String,
            english_name: String,
            phrases: BTreeMap<String, String>,
        }
        let File {
            name,
            english_name,
            mut phrases,
        } = serde_json::from_str(json).map_err(|error| error.to_string())?;
        let mut templates = Vec::with_capacity(PHRASES.len());
        for (index, &(phrase, key, placeholders)) in PHRASES.iter().enumerate() {
            debug_assert_eq!(phrase as usize, index);
            let template = phrases
                .remove(key)
                .ok_or_else(|| format!("no phrase `{key}`"))?;
            let mut found =
                template_placeholders(&template).map_err(|error| format!("`{key}`: {error}"))?;
            found.sort_unstable();
            let mut expected = placeholders.to_vec();
            expected.sort_unstable();
            if found != expected {
                return Err(format!(
                    "`{key}` has placeholders {found:?}, it must have {expected:?}"
                ));
            }
            templates.push(template);
        }
        if let Some(key) = phrases.keys().next() {
            return Err(format!("unknown phrase `{key}`"));
        }
        Ok(Self {
            tag,
            name,
            english_name,
            templates,
        })
    }

    /// The template of `phrase`, filled with `values` (placeholder, value).
    pub(crate) fn say(&self, phrase: Phrase, values: &[(&str, &str)]) -> String {
        let template = &self.templates[phrase as usize];
        let mut text = String::with_capacity(template.len() + 32);
        let mut rest = template.as_str();
        while let Some(open) = rest.find('{') {
            text.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else {
                break;
            };
            let name = &after[..close];
            match values.iter().find(|(placeholder, _)| *placeholder == name) {
                Some((_, value)) => text.push_str(value),
                None => text.push_str(&rest[open..open + close + 2]),
            }
            rest = &after[close + 1..];
        }
        text.push_str(rest);
        text
    }

    /// The direction a compass point (`"NE"`, as
    /// [`crate::guidance::cardinal_direction`] gives it) is said as, to fill
    /// a `{heading}`.
    pub(crate) fn heading(&self, cardinal: &str) -> String {
        let phrase = match cardinal {
            "N" => Phrase::HeadingN,
            "NE" => Phrase::HeadingNe,
            "E" => Phrase::HeadingE,
            "SE" => Phrase::HeadingSe,
            "S" => Phrase::HeadingS,
            "SW" => Phrase::HeadingSw,
            "W" => Phrase::HeadingW,
            _ => Phrase::HeadingNw,
        };
        self.say(phrase, &[])
    }
}

/// The `{name}` placeholders of a template, in order. A brace that does not
/// open or close a placeholder is an error.
fn template_placeholders(template: &str) -> Result<Vec<&str>, String> {
    let mut found = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find(['{', '}']) {
        if rest[open..].starts_with('}') {
            return Err("a `}` that closes no placeholder".to_string());
        }
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or_else(|| "a `{` that is never closed".to_string())?;
        let name = &after[..close];
        if name.is_empty() || name.contains('{') {
            return Err(format!("a malformed placeholder `{{{name}}}`"));
        }
        found.push(name);
        rest = &after[close + 1..];
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_file_parses_with_every_phrase() {
        for (tag, json) in LANGUAGE_FILES {
            if let Err(error) = Phrasebook::parse(tag, json) {
                panic!("locales/{tag}.json: {error}");
            }
        }
        assert_eq!(PHRASEBOOKS.len(), LANGUAGE_FILES.len());
    }

    #[test]
    fn every_file_in_locales_is_listed() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        let mut on_disk = std::fs::read_dir(&dir)
            .expect("locales directory")
            .map(|entry| entry.expect("locales entry").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        on_disk.sort();
        let mut listed = LANGUAGE_FILES
            .iter()
            .map(|(tag, _)| format!("{tag}.json"))
            .collect::<Vec<_>>();
        listed.sort();
        assert_eq!(
            on_disk, listed,
            "add each locales/<tag>.json to LANGUAGE_FILES in phrasebook.rs"
        );
    }

    #[test]
    fn language_files_keep_the_english_key_order() {
        // Not needed to read a file, but it keeps files side by side
        // comparable for translators and reviewers.
        // The keys as written (serde_json sorts an object's keys).
        let written = |json: &str| {
            json.lines()
                .filter_map(|line| {
                    let line = line.trim_start();
                    let key = line.strip_prefix('"')?.split('"').next()?;
                    (line.contains("\": ") && !matches!(key, "name" | "englishName" | "phrases"))
                        .then(|| key.to_string())
                })
                .collect::<Vec<_>>()
        };
        let english = written(LANGUAGE_FILES[0].1);
        let declared = PHRASES.iter().map(|(_, key, _)| *key).collect::<Vec<_>>();
        assert_eq!(english, declared, "en.json follows PHRASES");
        for (tag, json) in LANGUAGE_FILES {
            assert_eq!(written(json), english, "locales/{tag}.json key order");
        }
    }

    #[test]
    fn a_language_tag_resolves_by_its_primary_subtag() {
        assert_eq!(guidance_language("pl"), Some("pl"));
        assert_eq!(guidance_language("pl-PL"), Some("pl"));
        assert_eq!(guidance_language("PL"), Some("pl"));
        assert_eq!(guidance_language("pt_BR"), Some("pt"));
        assert_eq!(guidance_language(" de-AT "), Some("de"));
        assert_eq!(guidance_language("xx"), None);
        assert_eq!(guidance_language(""), None);
        assert_eq!(Phrasebook::for_language(Some("xx")).tag, "en");
        assert_eq!(Phrasebook::for_language(None).tag, "en");
    }

    #[test]
    fn languages_are_listed_english_first_with_their_names() {
        let languages = guidance_languages();
        assert_eq!(languages[0].tag, "en");
        let polish = languages
            .iter()
            .find(|language| language.tag == "pl")
            .expect("Polish");
        assert_eq!(polish.name, "Polski");
        assert_eq!(polish.english_name, "Polish");
    }

    #[test]
    fn templates_are_filled_once_without_rereading_values() {
        let english = Phrasebook::english();
        assert_eq!(
            english.say(Phrase::TurnLeftOnto, &[("road", "{road} Street")]),
            "Turn left onto {road} Street"
        );
        assert_eq!(
            english.say(
                Phrase::Toward,
                &[("instruction", "Turn left"), ("toward", "Kraków")]
            ),
            "Turn left toward Kraków"
        );
        assert_eq!(english.heading("SW"), "SW");
        assert_eq!(
            Phrasebook::for_language(Some("pl")).heading("N"),
            "na północ"
        );
    }

    #[test]
    fn malformed_templates_are_refused() {
        assert!(template_placeholders("Turn {left").is_err());
        assert!(template_placeholders("Turn left}").is_err());
        assert!(template_placeholders("Turn {}").is_err());
        assert_eq!(
            template_placeholders("{instruction} toward {toward}"),
            Ok(vec!["instruction", "toward"])
        );
        let english = LANGUAGE_FILES[0].1;
        let dropped = english.replace("Turn left onto {road}", "Turn left onto");
        assert!(
            Phrasebook::parse("en", &dropped)
                .unwrap_err()
                .contains("turn.left.onto")
        );
        let unknown = english.replace("\"start\":", "\"begin\": \"Go\", \"start\":");
        assert!(
            Phrasebook::parse("en", &unknown)
                .unwrap_err()
                .contains("begin")
        );
    }
}
