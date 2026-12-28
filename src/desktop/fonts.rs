use std::sync::Arc;

use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};

pub(super) fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    const CJK: &str = "Vulcan CJK";
    fonts.font_data.insert(
        CJK.into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/VulcanCJK-Regular.otf"
        ))),
    );
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        let chain = fonts.families.entry(family).or_default();
        // Keep the Latin/monospace face first, but render CJK punctuation
        // with the same text face as the surrounding Chinese, not an emoji face.
        let index = chain
            .iter()
            .position(|name| name == "NotoEmoji-Regular" || name == "emoji-icon-font")
            .unwrap_or(chain.len());
        chain.insert(index, CJK.into());
    }
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{FontId, RawInput};

    #[test]
    fn mixed_chinese_and_latin_text_has_glyphs_in_both_families() {
        let ctx = Context::default();
        install(&ctx);
        let _ = ctx.run(RawInput::default(), |ctx| {
            ctx.fonts_mut(|fonts| {
                for family in [FontFamily::Proportional, FontFamily::Monospace] {
                    assert!(fonts.has_glyphs(
                        &FontId::new(14.0, family),
                        "Vulcan 17864：打开窗口，保留转发。"
                    ));
                }
            });
        });
    }
}
