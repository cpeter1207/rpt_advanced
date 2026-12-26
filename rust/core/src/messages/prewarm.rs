//! Cache inputs from validated Fluent forms which need no runtime values.

use super::{
    MessageCatalog,
    projection::CompiledText,
    provider::{self, api, check, ffi::rptadv_catalog_text, view},
};
use std::{ffi::c_void, ptr};

impl MessageCatalog {
    // The renderer extracts complete sentences from the selected language and
    // the same compiled generation that will supply actual playback.
    fn warmup(&self, id: &str, fragment: *const c_void) -> Vec<String> {
        unsafe extern "C" fn receive(context: *mut c_void, cue: rptadv_catalog_text) {
            // SAFETY: the visitor alone owns the output during this call.
            unsafe { (*context.cast::<Vec<String>>()).push(provider::copy(cue)) };
        }
        let table = api().expect("live catalog").projection;
        let mut cues = Vec::new();
        // SAFETY: the borrowed ID, optional fragment and output are valid until return.
        if check(unsafe {
            table.warmup.unwrap()(
                self.handle.ptr(),
                view(id),
                fragment,
                Some(receive),
                ptr::from_mut(&mut cues).cast(),
            )
        })
        .is_err()
        {
            cues.clear();
        }
        cues
    }
    pub(crate) fn experimental_static_tts(&self, id: &str) -> Vec<String> {
        if id.is_empty() {
            return Vec::new();
        }
        self.warmup(id, ptr::null())
    }
    pub(crate) fn experimental_static_fragment(&self, fragment: &CompiledText) -> Vec<String> {
        self.warmup("", fragment.handle.ptr())
    }
    pub(crate) fn clock_warmup(&self) -> Vec<String> {
        self.warmup("", ptr::null())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::ENGLISH;

    use crate::messages::MAX_MESSAGE_BYTES;
    #[test]
    fn empty_message_id_never_requests_clock_prompts() {
        let catalog = MessageCatalog::from_sources("en-US", ENGLISH, None).unwrap();
        assert!(catalog.experimental_static_tts("").is_empty());
    }
    #[test]
    fn experimental_prewarm_keeps_complete_static_sentences_around_runtime_values() {
        let english = format!(
            "{ENGLISH}\n-cached-name = Repeater\ndynamic-warm =\n    .tts = Stay tuned. {{ $node }}. {{ -cached-name }} is ready!\ndynamic-select =\n    .tts = Before. {{ $state ->\n        [busy] Busy\n       *[idle] Idle\n    }}. After!\n"
        );
        let catalog = MessageCatalog::from_sources("en-US", &english, None).unwrap();
        assert_eq!(
            catalog.experimental_static_tts("dynamic-warm"),
            ["Stay tuned.", "Repeater is ready!"]
        );
        assert_eq!(
            catalog.experimental_static_tts("dynamic-select"),
            ["Before.", "Busy.", "After!", "Idle."]
        );
        assert!(!catalog.experimental_static_tts("site-time").is_empty());
        assert!(catalog.experimental_static_tts("missing-id").is_empty());
    }

    #[test]
    fn warms_nested_selects_and_native_references_without_runtime_arguments() {
        let english = format!(
            "{ENGLISH}\n\
             -greeting = Good Morning\n\
             day-label =\n\
             \x20   .name = {{ $day ->\n\
             \x20       [one] Monday\n\
             \x20      *[other] Tuesday\n\
             \x20   }}\n\
             forecast-clip =\n\
             \x20   .tts = Before. {{ $mode ->\n\
             \x20       [weekday] {{ day-label.name }}\n\
             \x20      *[greeting] {{ -greeting }}\n\
             \x20   }}. After!\n\
             recursive-clip = {{ recursive-clip }}\n\
             bounded-clip =\n\
             \x20   .tts = Before {{ recursive-clip }} and after.\n"
        );
        let catalog = MessageCatalog::from_sources("en-US", &english, None).unwrap();
        assert_eq!(
            catalog.experimental_static_tts("forecast-clip"),
            ["Before.", "Monday.", "After!", "Tuesday.", "Good Morning."]
        );
        assert_eq!(
            catalog.experimental_static_tts("duration-unit"),
            [
                "month", "months", "week", "weeks", "day", "days", "hour", "hours", "minute",
                "minutes", "second", "seconds",
            ]
        );
        assert_eq!(
            catalog.experimental_static_tts("bounded-clip"),
            ["Before", "and after."]
        );
    }

    #[test]
    fn warms_static_variants_of_a_nested_message_value_once() {
        let english = format!(
            "{ENGLISH}\n\
             net-name = {{ $net ->\n\
             \x20       [morning] Morning Net\n\
             \x20       [alternate] Morning Net\n\
             \x20      *[other] Evening Net\n\
             \x20   }}\n\
             net-warmup =\n\
             \x20   .tts = In progress. {{ {{ net-name }} }}. In progress. {{ $port }}\n"
        );
        let catalog = MessageCatalog::from_sources("en-US", &english, None).unwrap();
        assert_eq!(
            catalog.experimental_static_tts("net-warmup"),
            ["In progress.", "Morning Net.", "Evening Net."]
        );
    }

    #[test]
    fn warms_independent_sentences_once_when_a_localized_term_is_incomplete() {
        let english = format!("{ENGLISH}\nnet-location = Main hall\n");
        let bulletin = "net-bulletin =\n    .tts = Bienvenue. { -net-summary } Merci. { -net-summary }\n\
                        -net-type = Réseau\n\
                        -net-summary = { -net-type } ouvert. { net-location }.\n";

        for (location, expected) in [
            (
                "net-location = Salle nord",
                &["Bienvenue.", "Réseau ouvert.", "Salle nord.", "Merci."][..],
            ),
            ("", &["Bienvenue.", "Réseau ouvert.", "Merci."][..]),
        ] {
            let french = format!("{bulletin}{location}\n");
            let catalog = MessageCatalog::from_sources("fr-CA", &english, Some(&french)).unwrap();
            assert_eq!(catalog.experimental_static_tts("net-bulletin"), expected);
        }
    }

    #[test]
    fn warms_the_selected_term_attribute_variant_and_falls_back_for_an_invalid_placeable() {
        let english = format!("{ENGLISH}\nnet-ready =\n    .tts = Ready.\n");
        let french = "-station = Station\n    .gender = feminine\n\
                      net-ready =\n    .tts = { -station.gender ->\n        [feminine] Prête.\n       *[other] Prêt.\n    }\n";
        let catalog = MessageCatalog::from_sources("fr-CA", &english, Some(french)).unwrap();
        assert_eq!(catalog.experimental_static_tts("net-ready"), ["Prête."]);

        let malformed = format!("{french}invalid = {{ -station.gender }}\n");
        let catalog = MessageCatalog::from_sources("fr-CA", &english, Some(&malformed)).unwrap();
        assert_eq!(catalog.experimental_static_tts("net-ready"), ["Ready."]);
    }

    #[test]
    fn dynamic_bulletin_keeps_neighboring_cues_at_the_reference_limits() {
        const MAX_DEPTH: usize = 16;
        const MAX_PATTERNS: usize = 512;
        const HELPERS: &str = "live-value = { $node }\nclosing = { $node } Net closing.\n";
        for (within, expected) in [
            (true, &["Stand by.", "Net closing.", "Thank you."][..]),
            (false, &["Stand by.", "Thank you."][..]),
        ] {
            // The root bulletin and its closing reference each consume one visit.
            let references = "{ live-value } ".repeat(MAX_PATTERNS - 1 - usize::from(within));
            let wide = format!(
                "{ENGLISH}\n{HELPERS}bulletin =\n    .tts = Stand by. {references}{{ closing }} Thank you.\n"
            );
            let catalog = MessageCatalog::from_sources("en-US", &wide, None).unwrap();
            assert_eq!(catalog.experimental_static_tts("bulletin"), expected);

            let mut deep = format!("{ENGLISH}\n{HELPERS}");
            let mut reference = "closing".to_owned();
            for level in 0..MAX_DEPTH - 1 - usize::from(within) {
                let next = format!("bulletin-part-{level}");
                deep.push_str(&format!("{next} = {{ {reference} }}\n"));
                reference = next;
            }
            deep.push_str(&format!(
                "bulletin =\n    .tts = Stand by. {{ {reference} }} Thank you.\n"
            ));
            let catalog = MessageCatalog::from_sources("en-US", &deep, None).unwrap();
            assert_eq!(catalog.experimental_static_tts("bulletin"), expected);
        }
    }

    #[test]
    fn prewarm_checks_each_rendered_sentence_before_caching_it() {
        let fits = format!("{}.", "a".repeat(MAX_MESSAGE_BYTES - 1));
        let exceeds = format!("{}.", "b".repeat(MAX_MESSAGE_BYTES));
        let english = format!(
            "{ENGLISH}\nbulletin =\n    .tts = {fits} {exceeds} Bad {{ \"\\u0000\" }} cue. Back on air.\n"
        );
        let catalog = MessageCatalog::from_sources("en-US", &english, None).unwrap();
        assert_eq!(
            catalog.experimental_static_tts("bulletin"),
            [fits.as_str(), "Back on air."]
        );
    }

    #[test]
    fn resolves_each_real_daypart_for_the_selected_port_language() {
        let french = "\
greeting-evening =\n    .tts = Bonsoir\n\
greeting-afternoon =\n    .tts = Bonjour\n";
        let catalog = MessageCatalog::from_sources("fr-FR", ENGLISH, Some(french)).unwrap();
        assert_eq!(
            catalog.clock_warmup(),
            ["The time is", "Good Morning.", "Bonjour.", "Bonsoir."]
        );
    }

    #[test]
    fn warms_only_separable_dayparts_in_alternative_clock_templates() {
        let punctuated = ["Good Morning!", "Good Afternoon!", "Good Evening!"];
        let bounded = ["Good Morning.", "Good Afternoon.", "Good Evening."];
        for (pattern, expected) in [
            ("Heure locale { $time }. { $greeting_tts }.", &[][..]),
            ("{ $time }. Il est { $greeting_tts }.", &[][..]),
            ("{ $greeting_tts }. Il est { clock-reading }.", &[][..]),
            ("{ $greeting_tts }.{ $time }", &[][..]),
            ("Il est { $time }.", &[][..]),
            ("{ $greeting_tts } { $time }.", &[][..]),
            (
                "{ $greeting_tts }. The time is { $time }",
                &[
                    "The time is",
                    "Good Morning.",
                    "Good Afternoon.",
                    "Good Evening.",
                ][..],
            ),
            ("{ $greeting_tts }, il est { $time }.", &[][..]),
            ("{ $greeting_tts }! Il est { $time }.", &punctuated[..]),
            (
                "{ $greeting_tts }. The time is { $time } today.",
                &bounded[..],
            ),
        ] {
            let translation =
                format!("clock-reading = {{ $time }}\ntime-announcement =\n    .tts = {pattern}\n");
            let catalog =
                MessageCatalog::from_sources("fr-FR", ENGLISH, Some(&translation)).unwrap();
            assert_eq!(catalog.clock_warmup(), expected, "{pattern}");
        }
    }
}
