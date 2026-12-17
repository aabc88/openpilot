use super::style::{self, Anchor, Text};
use crate::{context::Context, onroad::model_renderer::math, paint::color, state::messages};
use openpilot_ui_framework::{draw::Draw, geometry::Rect, text::Font, text_layout, Error};

pub const WHITE: u32 = color(255, 255, 255, 255);
pub const GREEN: u32 = color(0, 255, 0, 230);

pub fn torque(context: &Context) -> Result<f64, crate::Error> {
    let messages = context.messages.borrow();
    let controls = messages::controls_state(&messages.state)?;
    if matches!(
        controls.get_lateral_control_state().which()?,
        openpilot_cereal::log_capnp::controls_state::lateral_control_state::Which::AngleState(_)
    ) {
        let speed = f64::from(messages::car_state(&messages.state)?.get_v_ego());
        let actual = f64::from(controls.get_curvature()) * speed.powi(2);
        let desired = f64::from(controls.get_desired_curvature()) * speed.powi(2);
        let difference = desired - actual;
        let compensation = f64::from(messages::live_parameters(&messages.state)?.get_roll())
            * 9.81
            * math::interp(speed, &[5.0, 15.0], &[0.0, 1.0])?;
        let maximum = context
            .ui
            .borrow()
            .slow
            .car
            .map_or(3.0, |car| car.max_lateral_accel);
        Ok(
            if messages::car_control(&messages.state)?.get_lat_active() {
                math::clip((actual - compensation + difference) / maximum, -1.0, 1.0)
            } else {
                0.0
            },
        )
    } else {
        Ok(-f64::from(
            messages::car_output(&messages.state)?
                .get_actuators_output()?
                .get_torque(),
        ))
    }
}

pub fn gear(context: &Context) -> Result<String, crate::Error> {
    use openpilot_cereal::car_capnp::car_state::GearShifter;
    let messages = context.messages.borrow();
    let car = messages::car_state(&messages.state)?;
    Ok(match car.get_gear_shifter() {
        Ok(GearShifter::Drive) => {
            if car.get_gear_step() > 0 {
                car.get_gear_step().to_string()
            } else {
                "D".into()
            }
        }
        Ok(GearShifter::Park) => "P".into(),
        Ok(GearShifter::Reverse) => "R".into(),
        Ok(GearShifter::Neutral) => "N".into(),
        Ok(GearShifter::Sport) => "S".into(),
        Ok(GearShifter::Low) => "L".into(),
        Ok(GearShifter::Brake) => "B".into(),
        Ok(GearShifter::Eco) => "E".into(),
        Ok(GearShifter::Unknown) => "U".into(),
        Ok(GearShifter::Manumatic) | Err(_) => "M".into(),
    })
}

pub fn driving_mode(context: &Context) -> Result<(String, u32), crate::Error> {
    let messages = context.messages.borrow();
    let (text, tint) = match messages::longitudinal_plan(&messages.state)?.get_my_driving_mode() {
        1 => ("eco", color(0, 255, 0, 200)),
        2 => ("safe", color(255, 165, 0, 200)),
        3 => ("norm", color(255, 255, 255, 200)),
        4 => ("high", color(255, 0, 0, 200)),
        _ => ("", color(255, 255, 255, 200)),
    };
    Ok((context.tr(text), tint))
}

/// Port of `openpilot/selfdrive/ui/device_temperature.py:comma_temperature_badge`.
pub fn comma_temperature_badge(
    sm: &openpilot_messaging::state::State,
    now: f64,
) -> Option<(String, u32)> {
    let topic = sm.topic("deviceState").ok()?;
    if !topic.alive || !topic.valid || !(0.0..=5.0).contains(&(now - topic.receive_time)) {
        return None;
    }
    let state = messages::device_state(sm).ok()?;
    let cpu = state.get_cpu_temp_c().ok()?;
    let gpu = state.get_gpu_temp_c().ok()?;
    let temperature = cpu
        .iter()
        .chain(gpu.iter())
        .map(f64::from)
        .filter(|t| t.is_finite() && *t > 0.0 && *t <= 150.0)
        .fold(None, |acc: Option<f64>, v| Some(acc.map_or(v, |a| a.max(v))))?;
    let t = temperature.clamp(50.0, 90.0);
    let red = (255.0 * ((t - 50.0) / 15.0).min(1.0)).round_ties_even() as u8;
    let green = if t <= 80.0 {
        (255.0 - 6.0 * (t - 65.0).max(0.0)).round_ties_even() as u8
    } else {
        (165.0 * (90.0 - t) / 10.0).round_ties_even() as u8
    };
    Some((format!("C {temperature:.1}°C"), color(red, green, 0, 230)))
}

fn draw_big_temperature_badge(
    draw: &mut dyn Draw,
    text: &str,
    tint: u32,
    right: f64,
    top: f64,
) -> Result<Rect, Error> {
    let scale = 0.85;
    let font = if text.is_ascii() || text.ends_with("°C") {
        Font::SemiBold
    } else {
        Font::Display
    };
    let font_size = (if text.is_ascii() || text.ends_with("°C") {
        38.0
    } else {
        30.0
    }) * scale;
    let (pad_x, pad_y) = (18.0 * scale, 8.0 * scale);
    let size = text_layout::measure(draw, font, text, font_size, 0.0);
    let width = f64::from(size.x) + pad_x * 2.0;
    let badge = Rect {
        x: math::float(right - width),
        y: math::float(top),
        width: math::float(width),
        height: math::float(f64::from(size.y) + pad_y * 2.0),
    };
    draw.rounded_segments(badge, 0.35, 8, color(0, 0, 0, 150), false)?;
    draw.rounded_outline(
        badge,
        openpilot_ui_framework::draw::RoundedOutline {
            roundness: 0.35,
            segments: 8,
            thickness: math::float(3.0 * scale),
            color: tint,
        },
    )?;
    crate::paint::text(
        draw,
        openpilot_ui_framework::geometry::Point {
            x: math::float(f64::from(badge.x) + pad_x),
            y: math::float(f64::from(badge.y) + pad_y),
        },
        crate::paint::Text {
            value: text,
            font,
            size: font_size,
            spacing: 0.0,
            color: tint,
        },
    )?;
    Ok(badge)
}

pub fn styled(
    draw: &mut dyn Draw,
    text: &str,
    position: [f64; 2],
    size: f64,
    tint: u32,
    anchor: Anchor,
) -> Result<(), Error> {
    style::text(
        draw,
        Text {
            value: text,
            position,
            size,
            font: Font::Display,
            color: tint,
            anchor,
            border: 1.0,
            shadow: 3.0,
            y_offset: 0.0,
        },
    )
}

/// The driving model's badge; where it was drawn, for what sits beside it.
pub(crate) fn badge(
    context: &Context,
    jetson: &mut super::jetson::JetsonHud,
    draw: &mut dyn Draw,
    rect: Rect,
) -> Result<Option<Rect>, Error> {
    let ui = context.ui.borrow();
    let status = &ui.slow;
    let mici = context.device_type == "mici";
    let jetlink = if mici {
        jetson.refresh(context);
        jetson
            .badge
            .as_ref()
            .map(|b| (b.text.as_str(), b.style.as_str()))
    } else {
        status
            .jetlink_badge
            .as_ref()
            .map(|b| (b.text.as_str(), b.style.as_str()))
    };
    let comma_temp = if context.big {
        let sm = context.messages.borrow();
        comma_temperature_badge(&sm.state, (context.now_monotonic)())
    } else {
        None
    };
    let big_right = f64::from(rect.x) + f64::from(rect.width) - (30.0 + 192.0) - 24.0;
    let big_top = f64::from(rect.y) + 24.0;
    if !(jetlink.is_some()
        || status.recovery_badge.is_some()
        || status.delivery_badge.is_some()
        || status.usbgpu_present
        || status.usbgpu_active
        || status.usbgpu_loading
        || status.usbgpu_startup_failed
        || status.internal_model_badge.is_some())
    {
        if let Some((temp_text, temp_tint)) = comma_temp {
            draw_big_temperature_badge(draw, &temp_text, temp_tint, big_right, big_top)?;
        }
        return Ok(None);
    }
    let mut style = if status.usbgpu_startup_failed {
        "error"
    } else if status.usbgpu_loading {
        "loading"
    } else if status.usbgpu_compile_pending {
        "compile_pending"
    } else if status.usbgpu_active {
        "active"
    } else if !status.usbgpu_compiled {
        "not_compiled"
    } else {
        "ready"
    };
    let mut text = if style == "compile_pending" {
        "eGPU REBOOT"
    } else if style == "error" {
        "eGPU ERROR"
    } else {
        "eGPU"
    };
    // The internal model's badge has the lowest priority: any eGPU state,
    // delivery or Jetlink badge replaces it.
    if !(status.usbgpu_present
        || status.usbgpu_active
        || status.usbgpu_loading
        || status.usbgpu_startup_failed)
    {
        if let Some(badge) = &status.internal_model_badge {
            text = &badge.text;
            style = &badge.style;
        }
    }
    if !(status.usbgpu_active || status.usbgpu_loading || status.usbgpu_startup_failed) {
        if let Some(badge) = &status.delivery_badge {
            text = &badge.text;
            style = &badge.style;
        }
    }
    if !status.usbgpu_active {
        if let Some((label, tone)) = jetlink {
            text = label;
            style = tone;
        }
        if let Some(badge) = &status.recovery_badge {
            text = &badge.text;
            style = &badge.style;
        }
    }
    if mici && !status.usbgpu_active && status.recovery_badge.is_none() {
        if let Some((value, tint)) = &jetson.timing {
            return jetson
                .paint_connected(draw, rect, context.big, text, value, *tint)
                .map(Some);
        }
    }
    let big = context.big;
    let tint = match style {
        "active" => color(0, 255, 0, if big { 210 } else { 230 }),
        "loading" => color(255, 255, 0, if big { 210 } else { 230 }),
        "error" => color(255, 0, 0, if big { 210 } else { 230 }),
        "compile_pending" | "not_compiled" => color(255, 165, 0, 230),
        _ => color(255, 255, 255, 210),
    };
    let font = if text.is_ascii() {
        Font::SemiBold
    } else {
        Font::Display
    };
    let font_size = if big {
        if text.is_ascii() {
            38.
        } else {
            30.
        }
    } else {
        22.
    };
    let (pad_x, pad_y) = if big { (18.0, 8.0) } else { (10.0, 5.0) };
    let size = text_layout::measure(draw, font, text, font_size, 0.0);
    let width = f64::from(size.x) + pad_x * 2.0;
    let badge = Rect {
        x: math::float(
            f64::from(rect.x) + f64::from(rect.width)
                - if big { 30.0 + 192.0 } else { 0.0 }
                - width
                - 24.0,
        ),
        y: math::float(f64::from(rect.y) + if big { 24.0 } else { 12.0 }),
        width: math::float(width),
        height: math::float(f64::from(size.y) + pad_y * 2.0),
    };
    draw.rounded_segments(badge, 0.35, 8, color(0, 0, 0, 150), false)?;
    draw.rounded_outline(
        badge,
        openpilot_ui_framework::draw::RoundedOutline {
            roundness: 0.35,
            segments: 8,
            thickness: if big { 3.0 } else { 2.0 },
            color: tint,
        },
    )?;
    crate::paint::text(
        draw,
        openpilot_ui_framework::geometry::Point {
            x: math::float(f64::from(badge.x) + pad_x),
            y: math::float(f64::from(badge.y) + pad_y),
        },
        crate::paint::Text {
            value: text,
            font,
            size: font_size,
            spacing: 0.0,
            color: tint,
        },
    )?;
    if let Some((temp_text, temp_tint)) = comma_temp {
        draw_big_temperature_badge(
            draw,
            &temp_text,
            temp_tint,
            big_right,
            f64::from(badge.y) + f64::from(badge.height) + 8.0,
        )?;
    }
    Ok(Some(badge))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::event;
    use openpilot_messaging::state::State;

    #[test]
    fn comma_temperature_badge_matches_python_gradient_and_freshness() {
        let mut sm = State::new(&["deviceState"], Default::default()).unwrap();
        let make = |cpu: &[f32], gpu: &[f32], valid: bool| {
            let mut msg = capnp::message::Builder::new_default();
            let mut ev = msg.init_root::<event::Builder<'_>>();
            ev.set_valid(valid);
            let mut ds = ev.init_device_state();
            let mut c = ds.reborrow().init_cpu_temp_c(cpu.len() as u32);
            for (i, v) in cpu.iter().enumerate() {
                c.set(i as u32, *v);
            }
            let mut g = ds.init_gpu_temp_c(gpu.len() as u32);
            for (i, v) in gpu.iter().enumerate() {
                g.set(i as u32, *v);
            }
            capnp::serialize::write_message_to_words(&msg)
        };

        sm.update(100.0, &[make(&[48.0, 65.0], &[62.0], true)])
            .unwrap();
        assert_eq!(
            comma_temperature_badge(&sm, 100.0),
            Some(("C 65.0°C".into(), color(255, 255, 0, 230)))
        );
        // Stale (> 5.0s) or negative age returns None.
        assert_eq!(comma_temperature_badge(&sm, 105.1), None);
        assert_eq!(comma_temperature_badge(&sm, 99.9), None);

        // Hot reading >= 90°C saturates to pure red.
        sm.update(101.0, &[make(&[95.0], &[f32::NAN], true)])
            .unwrap();
        assert_eq!(
            comma_temperature_badge(&sm, 101.0),
            Some(("C 95.0°C".into(), color(255, 0, 0, 230)))
        );

        // Invalid sample returns None.
        sm.update(102.0, &[make(&[60.0], &[], false)]).unwrap();
        assert_eq!(comma_temperature_badge(&sm, 102.0), None);
    }
}
