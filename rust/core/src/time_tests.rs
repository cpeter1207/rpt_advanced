use super::{
    messages::MessageCatalog,
    time::{TimeAnnouncement, TimeAnnouncementError, TimeFormat},
};

#[test]
fn announcement_accessors_expose_all_localized_forms() {
    let catalog =
        MessageCatalog::from_sources("en-US", include_str!("../../../messages/en-US.ftl"), None)
            .unwrap();
    let announcement = TimeAnnouncement::format(0, 5, TimeFormat::TwelveHour, &catalog).unwrap();
    assert!(announcement.text().contains("12:05 AM"));
    assert!(announcement.speech().contains("Good Morning"));
    assert_eq!(announcement.morse(), "12:05 AM");
}

#[test]
fn time_formatting_covers_clock_boundaries_and_readable_errors() {
    let catalog =
        MessageCatalog::from_sources("en-US", include_str!("../../../messages/en-US.ftl"), None)
            .unwrap();
    let midnight = TimeAnnouncement::format(0, 0, TimeFormat::TwentyFourHour, &catalog).unwrap();
    assert_eq!(midnight.morse(), "00:00");
    let afternoon = TimeAnnouncement::format(12, 0, TimeFormat::TwelveHour, &catalog).unwrap();
    assert!(afternoon.speech().contains("Good Afternoon"));
    let evening = TimeAnnouncement::format(17, 0, TimeFormat::TwelveHour, &catalog).unwrap();
    assert!(evening.speech().contains("Good Evening"));

    assert_eq!(TimeFormat::try_from(12), Ok(TimeFormat::TwelveHour));
    assert_eq!(TimeFormat::try_from(24), Ok(TimeFormat::TwentyFourHour));
    assert_eq!(TimeFormat::TwelveHour.clock(0, 5).unwrap(), "12:05 AM");
    assert_eq!(TimeFormat::TwentyFourHour.clock(0, 5).unwrap(), "00:05");
    assert_eq!(
        TimeFormat::TwentyFourHour.clock(24, 0),
        Err(TimeAnnouncementError::InvalidTime)
    );
    let format_error = TimeFormat::try_from(8).unwrap_err();
    assert_eq!(format_error.to_string(), "invalid time announcement format");
    let hour_error = TimeAnnouncement::format(-1, 0, TimeFormat::TwelveHour, &catalog).unwrap_err();
    assert_eq!(hour_error.to_string(), "invalid civil time");
    assert_eq!(
        TimeAnnouncement::format(10, 60, TimeFormat::TwentyFourHour, &catalog),
        Err(TimeAnnouncementError::InvalidTime)
    );
}

#[test]
fn english_speech_preserves_the_distinct_zero_and_exact_hour_rules() {
    let catalog =
        MessageCatalog::from_sources("en-US", include_str!("../../../messages/en-US.ftl"), None)
            .unwrap();
    let cases = [
        (
            0,
            0,
            TimeFormat::TwentyFourHour,
            "zero hundred hours",
            "00:00",
        ),
        (0, 5, TimeFormat::TwentyFourHour, "zero oh five", "00:05"),
        (
            1,
            0,
            TimeFormat::TwentyFourHour,
            "oh one hundred hours",
            "01:00",
        ),
        (
            14,
            0,
            TimeFormat::TwentyFourHour,
            "fourteen hundred hours",
            "14:00",
        ),
        (
            14,
            5,
            TimeFormat::TwentyFourHour,
            "fourteen oh five",
            "14:05",
        ),
        (
            12,
            0,
            TimeFormat::TwelveHour,
            "twelve o'clock PM",
            "12:00 PM",
        ),
        (1, 5, TimeFormat::TwelveHour, "one oh five AM", "1:05 AM"),
    ];
    for (hour, minute, format, spoken, written) in cases {
        let announcement = TimeAnnouncement::format(hour, minute, format, &catalog).unwrap();
        assert!(
            announcement
                .speech()
                .ends_with(&format!("The time is {spoken}.")),
            "{:?}, {}:{}",
            announcement.speech(),
            hour,
            minute
        );
        assert!(
            announcement
                .text()
                .ends_with(&format!("The time is {written}."))
        );
        assert_eq!(announcement.morse(), written);
    }
}

#[test]
fn localized_clock_preserves_distinct_second_readings_and_component_order() {
    let english = include_str!("../../../messages/en-US.ftl");
    let en = MessageCatalog::from_sources("en-US", english, None).unwrap();
    let clock = TimeFormat::TwentyFourHour;
    let announcement = TimeAnnouncement::format_with_seconds(1, 5, Some(9), clock, &en).unwrap();
    assert_eq!(
        announcement.speech(),
        "Good Morning. The time is oh one oh five and nine seconds."
    );
    assert_eq!(announcement.morse(), "01:05:09");

    let seconds = TimeFormat::TwelveHour.forms(1, 0, Some(1), &en).unwrap();
    assert_eq!(seconds.tts, "one oh oh and oh one second AM");
    assert_eq!(seconds.text, "1:00:01 AM");
    assert_eq!(
        clock.forms(1, 5, Some(60), &en),
        Err(TimeAnnouncementError::InvalidTime)
    );
    let whole_hour = clock.forms(14, 0, Some(0), &en).unwrap();
    assert_eq!(whole_hour.tts, "fourteen hundred hours");

    let translated =
        "clock-twenty-four-hour =\n    .tts = Minute { $minute }{ $join }Heure { $hour }";
    let fr = MessageCatalog::from_sources("fr-FR", english, Some(translated)).unwrap();
    let parts = clock.fragment_forms(14, 15, None, &fr).unwrap();
    assert_eq!(
        parts
            .tts
            .strip_prefix('\u{2067}')
            .unwrap()
            .strip_suffix('\u{2069}')
            .unwrap()
            .split('\u{2063}')
            .collect::<Vec<_>>(),
        ["Minute fifteen", "Heure fourteen"]
    );
    assert_eq!(parts.morse, "14:15");
}

#[test]
fn clock_announcement_marks_only_the_spoken_value_with_its_component_boundaries() {
    let en =
        MessageCatalog::from_sources("en-US", include_str!("../../../messages/en-US.ftl"), None)
            .unwrap();
    let time =
        TimeAnnouncement::format_with_fragments(14, 0, TimeFormat::TwentyFourHour, &en).unwrap();
    assert_eq!(
        time.speech(),
        "Good Afternoon. The time is \u{2067}fourteen\u{2063}hundred\u{2063}hours\u{2069}."
    );
    assert_eq!(time.text(), "Good Afternoon. The time is 14:00.");
    assert_eq!(time.morse(), "14:00");
}
