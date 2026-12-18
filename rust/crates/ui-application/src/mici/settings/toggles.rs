use crate::{
    context::{Action, Context, Event},
    mici::widgets::big_button::{BigButton, Kind},
    paint,
    params::{binding::Binding, Read},
    state::messages,
};
use openpilot_ui_framework::{
    callback::Callback,
    canvas::Canvas,
    draw::Draw,
    navigation::NavWidget,
    scroller::Scroller,
    widget::{Frame, Property, RenderResult, Widget, WidgetHandle, WidgetState},
    Error,
};
use std::collections::BTreeMap;
pub struct Toggles {
    state: WidgetState,
    context: Context,
    pub scroller: Scroller,
    indices: BTreeMap<&'static str, usize>,
}
const DEFINITIONS: &[(&str, &str, &str, bool)] = &[
    ("ExperimentalMode", "experimental mode", "실험 모드", false),
    ("IsMetric", "use metric units", "미터법 사용", false),
    (
        "IsLdwEnabled",
        "lane departure warnings",
        "차선 이탈 경고",
        false,
    ),
    (
        "AlwaysOnDM",
        "always-on driver monitor",
        "상시 운전자 모니터링",
        false,
    ),
    (
        "RecordFront",
        "record & upload driver camera",
        "운전자 영상 녹화 및 업로드",
        true,
    ),
    (
        "RecordAudio",
        "record & upload mic audio",
        "마이크 녹음 및 업로드",
        true,
    ),
    (
        "OpenpilotEnabledToggle",
        "enable ssikssik pilot",
        "씩씩파일럿 사용",
        true,
    ),
];
impl Toggles {
    pub fn create(context: Context, canvas: &mut Canvas) -> Result<WidgetHandle, Error> {
        let fps = context.target_fps();
        let content = Self::new(context.clone(), canvas)?;
        let widget = WidgetHandle::new(NavWidget::new(
            Box::new(content),
            fps,
            f64::from(canvas.renderer.config.height()),
        ));
        let weak = widget.downgrade();
        let actions = context.actions.clone();
        context.listen(
            Event::Engaged,
            Callback::new(move |()| {
                let result = (|| -> Result<(), crate::Error> {
                    let Some(widget) = weak.upgrade() else {
                        return Ok(());
                    };
                    let mut nav = widget.get_mut::<NavWidget>()?;
                    let content = (nav.content.as_mut() as &mut dyn std::any::Any)
                        .downcast_mut::<Toggles>()
                        .ok_or(Error::Contract("Mici toggles content missing"))?;
                    content.refresh()?;
                    Ok(())
                })();
                if let Err(error) = result {
                    actions.push(Action::Failure(error));
                }
            }),
        );
        Ok(widget)
    }
    fn new(context: Context, canvas: &mut Canvas) -> Result<Self, Error> {
        let fps = context.target_fps();
        let mut scroller = Scroller::new(true, false, !context.pc, fps);
        scroller.indicator = Some(paint::texture(
            canvas,
            "icons_mici/settings/horizontal_scroll_indicator.png",
            (96, 48),
        )?);
        let korean = crate::mici::korean(&context);
        let mut personality = BigButton::new(
            if korean {
                "주행 성향"
            } else {
                "driving personality"
            },
            fps,
            |path, size| paint::texture(canvas, path, size),
        )?;
        personality.set_multiple(
            (if korean {
                ["적극적", "표준", "여유롭게", "더 여유롭게"]
            } else {
                ["aggressive", "standard", "relaxed", "moreRelaxed"]
            })
            .into_iter()
            .map(str::to_owned)
            .collect(),
        )?;
        personality.binding = Some(Binding {
            params: context.params.clone(),
            key: "LongitudinalPersonality".into(),
            asynchronous: true,
        });
        personality.refresh_param()?;
        scroller.add(Box::new(personality))?;
        let mut indices = BTreeMap::from([("LongitudinalPersonality", 0)]);
        for (key, text, translated, restart) in DEFINITIONS {
            let mut button = BigButton::new(
                if korean { translated } else { text },
                fps,
                |path, size| paint::texture(canvas, path, size),
            )?;
            button.kind = Kind::Toggle(context.params.boolean(key)?);
            button.binding = Some(Binding {
                params: context.params.clone(),
                key: (*key).into(),
                asynchronous: false,
            });
            if *restart {
                let context = context.clone();
                button.changed = Some(Callback::new(move |_| {
                    if let Err(error) = context.params.put_bool("OnroadCycleRequested", true) {
                        context.actions.push(Action::Failure(error));
                    }
                }));
            }
            if matches!(
                *key,
                "OpenpilotEnabledToggle" | "RecordFront" | "RecordAudio"
            ) {
                if *key == "RecordFront" && context.params.boolean("RecordFrontLock")? {
                    button.state.enabled = false.into();
                } else {
                    let ui = context.ui.clone();
                    button.state.enabled =
                        Property::Dynamic(Box::new(move || !ui.borrow().engaged));
                }
            }
            indices.insert(*key, scroller.len());
            scroller.add(Box::new(button))?;
        }
        if context.params.boolean("ShowDebugInfo")? {
            context.actions.push(Action::ShowTouches(true));
            context.actions.push(Action::ShowFps(true));
        }
        Ok(Self {
            state: WidgetState::default(),
            context,
            scroller,
            indices,
        })
    }
    fn button(&mut self, key: &str) -> Result<&mut BigButton, Error> {
        let index = *self
            .indices
            .get(key)
            .ok_or(Error::Contract("Mici toggle missing"))?;
        self.scroller
            .item_mut(index)
            .and_then(|item| (item as &mut dyn std::any::Any).downcast_mut::<BigButton>())
            .ok_or(Error::Contract("Mici toggle type mismatch"))
    }
    pub fn refresh(&mut self) -> Result<(), Error> {
        self.context.refresh_params()?;
        let (car, longitudinal) = {
            let ui = self.context.ui.borrow();
            (ui.slow.car, ui.slow.has_longitudinal_control)
        };
        if car.is_some() {
            if longitudinal {
                self.button("ExperimentalMode")?.state.visible = true.into();
                self.button("LongitudinalPersonality")?.state.visible = true.into();
            } else {
                let button = self.button("ExperimentalMode")?;
                button.state.visible = false.into();
                button.set_checked(false);
                self.context.params.remove("ExperimentalMode")?;
            }
        }
        for (key, _, _, _) in DEFINITIONS {
            let value = self.context.params.boolean(key)?;
            self.button(key)?.set_checked(value);
        }
        Ok(())
    }
}
impl Widget for Toggles {
    fn state(&self) -> &WidgetState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }
    fn show(&mut self, frame: &Frame<'_>) {
        self.scroller.show(frame);
        if let Err(error) = self.refresh() {
            self.context.actions.push(Action::Failure(error.into()));
        }
    }
    fn update(&mut self, _: &Frame<'_>, _: &mut dyn Draw) -> Result<(), Error> {
        let value = {
            let messages = self.context.messages.borrow();
            if messages
                .state
                .topic("selfdriveState")
                .map_err(crate::Error::from)?
                .updated
            {
                Some(i32::from(u16::from(
                    messages::selfdrive_state(&messages.state)?
                        .get_personality()
                        .map_err(crate::Error::from)?,
                )))
            } else {
                None
            }
        };
        if let Some(value) = value {
            let change = {
                let ui = self.context.ui.borrow();
                ui.started && ui.personality != value
            };
            if change {
                let button = self.button("LongitudinalPersonality")?;
                let Kind::Multiple { options, .. } = &button.kind else {
                    return Err(Error::Contract("personality is not a multiple toggle"));
                };
                button.value = options
                    .get(
                        usize::try_from(value)
                            .map_err(|_| Error::Contract("negative personality"))?,
                    )
                    .ok_or(Error::Contract("personality out of range"))?
                    .clone();
            }
            self.context.ui.borrow_mut().personality = value;
        }
        Ok(())
    }
    fn paint(&mut self, frame: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
        self.scroller.state.enabled = self.state.enabled.get().into();
        self.scroller.set_rect(self.state.rect);
        self.scroller.render(frame, draw)
    }
}
