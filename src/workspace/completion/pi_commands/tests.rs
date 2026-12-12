use super::*;

#[test]
fn pi_command_prefix_respects_paths_urls_and_token_boundaries() {
    for (input, expected) in [
        ("/mo| keep", Some(("/mo", false))),
        ("Use /skill:rev| now", Some(("/skill:rev", true))),
        ("Use (/skill:rev|)", Some(("/skill:rev", true))),
        ("Use `/skill:rev|`", Some(("/skill:rev", true))),
        ("α\nUse /skill:rev|", Some(("/skill:rev", true))),
        ("Use /model|", None),
        ("Use not/skill:rev|", None),
        ("Use ./skill:rev|", None),
        ("Use ../skill:rev|", None),
        ("Use /a/skill:rev|", None),
        ("/usr/bi|", None),
        ("/skill:re|view", None),
        ("Use https://host/?q=[/skill:rev|]", None),
        ("Use //host/skill:rev|", None),
        ("[relative](/skill:rev|)", None),
        ("read \"/skill:rev|\"", None),
        ("read \"/with spaces /skill:rev|\"", None),
    ] {
        let (before, after) = input.split_once('|').unwrap();
        let document = Document::from_pi_draft(&format!("{before}{after}"));
        let got = prefix(&document, before.len(), 12);
        assert_eq!(
            got.as_ref()
                .map(|prefix| (prefix.query.as_str(), prefix.session.inline)),
            expected,
            "{input}"
        );
        if let Some(prefix) = got {
            assert_eq!(document.slice(prefix.start..before.len()), prefix.query);
        }
    }
}
