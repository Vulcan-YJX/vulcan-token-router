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
        fonts.families.entry(family).or_default().push(CJK.into());
    }
    ctx.set_fonts(fonts);
}
