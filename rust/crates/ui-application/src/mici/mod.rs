pub mod layouts;
pub mod settings;
pub mod widgets;

pub mod onroad;

pub(crate) fn korean(context: &crate::context::Context) -> bool {
    context
        .translations
        .update(|catalog| catalog.language() == "ko")
}
