use super::*;
use crate::params::{datetime, typed};
impl Software {
    pub(super) fn refresh(&mut self) -> Result<(), Error> {
        let context = self.context.clone();
        let onroad = context.ui.borrow().started;
        self.item(0)?.state.visible = onroad.into();
        let description = context.params.string("UpdaterCurrentDescription")?;
        let notes = context
            .params
            .bytes("UpdaterCurrentReleaseNotes")?
            .unwrap_or_default();
        self.item(1)?
            .action_mut::<TextAction>()
            .ok_or(Error::Contract("software version"))?
            .text = description.into();
        self.item(1)?.description = String::from_utf8_lossy(&notes).into_owned().into();
        self.item(2)?.state.visible = (!onroad).into();
        let mut state = context.params.string("UpdaterState")?;
        if state.is_empty() {
            state = "idle".into();
        }
        let failed = typed::integer_value(context.params.as_ref(), "UpdateFailedCount", false)?
            .is_some_and(|value| value != "0" && !value.starts_with('-'));
        let fetch = context.params.boolean("UpdaterFetchAvailable")?;
        let available = context.params.boolean("UpdateAvailable")?;
        if state != "idle" {
            self.waiting = None;
            let text = match state.as_str() {
                "checking..." | "downloading..." | "finalizing update..." => context.tr(&state),
                _ => state.clone(),
            };
            self.button(2)?.state.enabled = false.into();
            self.button(2)?.value = text.into();
        } else {
            let (value, text) = if failed {
                (context.tr("failed to check for update"), "CHECK")
            } else if fetch {
                (context.tr("update available"), "DOWNLOAD")
            } else {
                let raw = context.params.string("LastUpdateTime")?;
                let value = if let Some(date) = datetime::parse(&raw) {
                    context
                        .tr("up to date, last checked {}")
                        .replace("{}", &time::ago(&context, date)?)
                } else {
                    context.tr("up to date, last checked never")
                };
                (value, "CHECK")
            };
            self.button(2)?.value = value.into();
            self.button(2)?.text = context.tr(text).into();
            if self
                .waiting
                .is_some_and(|start| (context.now_monotonic)() - start > 10.0)
            {
                self.waiting = None;
            }
            let enabled = self.waiting.is_none();
            self.button(2)?.state.enabled = enabled.into();
        }
        self.item(4)?.state.visible = (!context.params.boolean("IsTestedBranch")?).into();
        self.button(4)?.value = context.params.string("UpdaterTargetBranch")?.into();
        self.item(3)?.state.visible = (!onroad && available).into();
        if available {
            let description = context.params.string("UpdaterNewDescription")?;
            let notes = context
                .params
                .bytes("UpdaterNewReleaseNotes")?
                .unwrap_or_default();
            self.button(3)?.text = context.tr("INSTALL").into();
            self.button(3)?.value = description.into();
            self.item(3)?.description = String::from_utf8_lossy(&notes).into_owned().into();
            self.button(3)?.state.enabled = true.into();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::{Actions, PrimeStatus, Translations},
        device::{Config as DeviceConfig, Device},
        params::store::Store,
        state::{messages, ModelStatus, UiState},
    };
    use openpilot_messaging::runtime::SubMaster;
    use openpilot_ui_framework::multilang::Multilang;
    use std::{path::PathBuf, sync::Arc};
    use tempfile::tempdir;

    fn test_context(tmp: &tempfile::TempDir) -> Context {
        test_context_with_lang(tmp, "en")
    }

    fn test_context_with_lang(tmp: &tempfile::TempDir, lang: &str) -> Context {
        let params = Rc::new(Store::new(
            openpilot_params::Params::open(tmp.path(), "params").unwrap(),
        ));
        let memory = Rc::new(Store::new(
            openpilot_params::Params::open(tmp.path(), "memory").unwrap(),
        ));
        let translations_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openpilot/selfdrive/ui/translations");
        Context {
            ui: Rc::new(RefCell::new(
                UiState::new(params.as_ref(), 0.0, ModelStatus::default()).unwrap(),
            )),
            messages: Rc::new(RefCell::new(
                SubMaster::detached(&messages::services(true), Default::default()).unwrap(),
            )),
            device: Rc::new(RefCell::new(Device::new(DeviceConfig {
                big: true,
                pc: false,
                mici: false,
                target_fps: 20,
            }))),
            params,
            memory,
            translations: Translations::new(
                Multilang::new(&translations_root, Some(lang)).unwrap(),
            ),
            prime: Arc::new(PrimeStatus::default()),
            api: crate::services::Api::new(
                "http://127.0.0.1:1".into(),
                tmp.path().into(),
                tmp.path().into(),
            ),
            poll_gate: Arc::default(),
            actions: Actions::default(),
            big: true,
            pc: false,
            device_type: "tizi".into(),
            now_monotonic: Rc::new(|| 100.0),
            model_status: Rc::new(|| Ok(ModelStatus::default())),
            now_wall: Rc::new(chrono::Local::now),
            source_root: tmp.path().into(),
            persist_root: tmp.path().into(),
            callbacks: Rc::default(),
        }
    }

    #[test]
    fn download_check_button_is_hidden_while_onroad_and_visible_offroad() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut software = Software::new(context.clone()).unwrap();

        context.ui.borrow_mut().started = false;
        software.refresh().unwrap();
        assert!(!software.item(0).unwrap().state.visible.get());
        assert!(software.item(2).unwrap().state.visible.get());

        context.ui.borrow_mut().started = true;
        software.refresh().unwrap();
        assert!(software.item(0).unwrap().state.visible.get());
        assert!(!software.item(2).unwrap().state.visible.get());
    }

    #[test]
    fn target_branch_button_is_hidden_when_is_tested_branch_is_set() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        context.params.put_bool("IsTestedBranch", true).unwrap();
        let mut software = Software::new(context.clone()).unwrap();
        assert!(!software.item(4).unwrap().state.visible.get());

        software.refresh().unwrap();
        assert!(!software.item(4).unwrap().state.visible.get());

        context.params.put_bool("IsTestedBranch", false).unwrap();
        software.refresh().unwrap();
        assert!(software.item(4).unwrap().state.visible.get());
    }

    #[test]
    fn software_labels_match_origin_main_and_translate_into_korean() {
        let tmp = tempdir().unwrap();
        let context = test_context_with_lang(&tmp, "ko");
        let mut software = Software::new(context.clone()).unwrap();

        assert_eq!(
            software.item(0).unwrap().title.get(),
            "업데이트는 차량 전원이 꺼져 있을 때만 다운로드됩니다."
        );
        assert_eq!(software.item(1).unwrap().title.get(), "현재 버전");
        assert_eq!(software.item(2).unwrap().title.get(), "다운로드");
        assert_eq!(software.button(2).unwrap().text.get(), "확인");
        assert_eq!(software.item(3).unwrap().title.get(), "업데이트 설치");
        assert_eq!(software.button(3).unwrap().text.get(), "설치");
        assert_eq!(software.item(4).unwrap().title.get(), "대상 브랜치");
        assert_eq!(software.button(4).unwrap().text.get(), "선택");
        assert_eq!(software.item(5).unwrap().title.get(), "제거");
        assert_eq!(software.button(5).unwrap().text.get(), "제거");

        context.params.put_bool("UpdateAvailable", true).unwrap();
        context
            .params
            .put("UpdaterState", b"checking...")
            .unwrap();
        software.refresh().unwrap();
        assert!(software.item(3).unwrap().state.visible.get());
        assert_eq!(software.button(3).unwrap().text.get(), "설치");
        assert_eq!(software.button(2).unwrap().value.get(), "확인 중...");
    }
}
