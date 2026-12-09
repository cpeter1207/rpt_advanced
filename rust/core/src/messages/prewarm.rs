//! Cache inputs from validated Fluent forms which need no runtime values.
use super::{
    CatalogLayer, Daypart, FluentArgs, MAX_MESSAGE_BYTES, Message, MessageCatalog,
    projection::CompiledText,
};
use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement};
use std::collections::BTreeSet;

#[path = "../../../media-support/src/sentences.rs"]
mod sentences;

impl MessageCatalog {
    fn warmup_layers(&self) -> impl Iterator<Item = &CatalogLayer> {
        self.overlays
            .iter()
            .rev()
            .chain(std::iter::once(&self.english))
            .flat_map(|layer| std::iter::once(layer).chain(layer.lower.iter().rev()))
    }

    fn warmup_pattern(&self, id: &str) -> Option<(&CatalogLayer, &Pattern<&str>)> {
        self.warmup_layers().find_map(|layer| {
            let message = layer.bundle.get_message(id)?;
            Some((layer, message.get_attribute("tts")?.value()))
        })
    }

    /// Resolve complete static TTS sentences in the preferred Fluent message.
    pub(crate) fn experimental_static_tts(&self, id: &str) -> Vec<String> {
        self.warmup_pattern(id)
            .map(|(layer, pattern)| static_sentences(layer, pattern))
            .unwrap_or_default()
    }

    /// Resolve complete static sentences in a checked inline speech expression.
    pub(crate) fn experimental_static_fragment(&self, fragment: &CompiledText) -> Vec<String> {
        self.warmup_layers()
            .find_map(|layer| {
                let pattern = fragment.pattern_for(layer.bundle.locales.first()?)?;
                Some(static_sentences(layer, pattern))
            })
            .unwrap_or_default()
    }

    /// Render a static effective speech form without substituting sample telemetry.
    #[cfg(test)]
    pub(crate) fn static_tts(&self, id: &str) -> Option<String> {
        let (layer, pattern) = self.warmup_pattern(id)?;
        let mut errors = Vec::new();
        let text = layer
            .bundle
            .format_pattern(pattern, Some(&FluentArgs::new()), &mut errors);
        (errors.is_empty() && text.len() <= MAX_MESSAGE_BYTES && !text.contains('\0'))
            .then(|| text.into_owned())
    }

    /// Extract the fixed clock cue and independently resolved daypart sentences.
    pub(crate) fn clock_warmup(&self) -> Vec<String> {
        let elements = self
            .warmup_pattern("time-announcement")
            .map_or(&[][..], |(_, pattern)| pattern.elements.as_slice());
        let [
            greeting,
            PatternElement::TextElement { value },
            time,
            ending @ ..,
        ] = elements
        else {
            return Vec::new();
        };
        let variable_is = |element: &PatternElement<&str>, name: &str| {
            matches!(element, PatternElement::Placeable {
                expression: Expression::Inline(InlineExpression::VariableReference { id })
            } if id.name == name)
        };
        if !variable_is(greeting, "greeting_tts") || !variable_is(time, "time") {
            return Vec::new();
        }
        let Some((punctuation, cue)) = value.split_once(char::is_whitespace) else {
            return Vec::new();
        };
        if punctuation.is_empty() || !punctuation.chars().all(|c| matches!(c, '.' | '!' | '?')) {
            return Vec::new();
        }
        let mut forms = Vec::new();
        // The adapter only treats the stock cue as a separately reusable clock part.
        let clock_ending = ending.is_empty()
            || matches!(ending, [PatternElement::TextElement { value }] if value.trim() == ".");
        if cue.trim() == "The time is" && clock_ending {
            forms.push(cue.trim().to_owned());
        }
        forms.extend(
            [Daypart::Morning, Daypart::Afternoon, Daypart::Evening]
                .into_iter()
                .filter_map(|daypart| self.format(&Message::Greeting { daypart }).ok())
                .filter(|forms| !forms.tts.trim().is_empty())
                .map(|forms| format!("{}{punctuation}", forms.tts)),
        );
        forms
    }
}

// A missing runtime value is represented only while extracting cache candidates.
const VARIABLE: &str = "RPTADVVARIABLE\u{fffc}";

const MAX_DEPTH: usize = 16;
const MAX_FORMS: usize = 64;
const MAX_PATTERNS: usize = 512;

struct StaticSpeech<'a> {
    layer: &'a CatalogLayer,
    arguments: FluentArgs<'a>,
    trail: Vec<*const Pattern<&'a str>>,
    remaining: usize,
}

impl<'a> StaticSpeech<'a> {
    fn expand(&mut self, pattern: &'a Pattern<&'a str>) -> Vec<String> {
        let key = std::ptr::from_ref(pattern);
        if self.remaining == 0 || self.trail.len() == MAX_DEPTH || self.trail.contains(&key) {
            return vec![VARIABLE.into()];
        }
        self.remaining -= 1;
        self.trail.push(key);
        let mut forms = vec![String::new()];
        for element in &pattern.elements {
            let expression = match element {
                PatternElement::TextElement { value } => {
                    for form in &mut forms {
                        form.push_str(value);
                    }
                    continue;
                }
                PatternElement::Placeable { expression } => expression,
            };
            // Fluent stays authoritative for argument-free selects, terms and formatting.
            let isolated = Pattern {
                elements: vec![element.clone()],
            };
            let mut errors = Vec::new();
            let value =
                self.layer
                    .bundle
                    .format_pattern(&isolated, Some(&self.arguments), &mut errors);
            if errors.is_empty() {
                for form in &mut forms {
                    form.push_str(&value);
                }
            } else {
                let choices = self.unresolved(expression);
                forms = forms
                    .iter()
                    .flat_map(|prefix| choices.iter().map(|part| prefix.clone() + part))
                    .take(MAX_FORMS)
                    .collect();
            }
        }
        self.trail.pop();
        forms
    }

    fn unresolved(&mut self, expression: &'a Expression<&'a str>) -> Vec<String> {
        let reference = match expression {
            Expression::Select { variants, .. } => {
                return variants
                    .iter()
                    .flat_map(|variant| self.expand(&variant.value))
                    .take(MAX_FORMS)
                    .collect();
            }
            Expression::Inline(InlineExpression::Placeable { expression }) => {
                return self.unresolved(expression);
            }
            Expression::Inline(InlineExpression::MessageReference { id, attribute }) => {
                self.layer.bundle.get_message(id.name).and_then(|message| {
                    if let Some(attribute) = attribute {
                        message
                            .get_attribute(attribute.name)
                            .map(|attr| attr.value())
                    } else {
                        message.value()
                    }
                })
            }
            // A term attribute used as a selector belongs to the Select arm above.
            Expression::Inline(InlineExpression::TermReference { id, .. }) => {
                self.layer.resource.entries().find_map(|entry| match entry {
                    Entry::Term(term) if term.id.name == id.name => Some(&term.value),
                    _ => None,
                })
            }
            _ => None,
        };
        if let Some(pattern) = reference {
            self.expand(pattern)
        } else {
            vec![VARIABLE.into()]
        }
    }
}

fn static_sentences<'a>(layer: &'a CatalogLayer, pattern: &'a Pattern<&'a str>) -> Vec<String> {
    let forms = StaticSpeech {
        layer,
        arguments: FluentArgs::new(),
        trail: Vec::new(),
        remaining: MAX_PATTERNS,
    }
    .expand(pattern);
    let mut unique = BTreeSet::new();
    forms
        .iter()
        .flat_map(|rendered| rendered.split(VARIABLE))
        .flat_map(sentences::split)
        .filter(|fragment| {
            !fragment.contains('\0')
                && fragment.len() <= MAX_MESSAGE_BYTES
                && fragment.chars().any(char::is_alphanumeric)
                && unique.insert(*fragment)
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::ENGLISH;

    #[test]
    fn selects_effective_tts_without_inventing_arguments_for_other_forms() {
        let english = format!(
            "{ENGLISH}\ncustom-cached =\n    .text = Time {{ $time }}\n    .tts = Static clip\n    .morse = TIME {{ $time }}\n"
        );
        let catalog = MessageCatalog::from_sources("en-US", &english, None).unwrap();
        assert_eq!(
            catalog.static_tts("custom-cached").as_deref(),
            Some("Static clip")
        );
        assert_eq!(catalog.static_tts("site-time"), None);
        assert_eq!(catalog.static_tts("missing-id"), None);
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
