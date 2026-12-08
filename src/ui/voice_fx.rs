//! Configurações › Experimental › Modificador de voz: presets, um slider por efeito e o
//! "Ouvir minha voz". Aparece embaixo do interruptor, só com ele ligado.
use iced::widget::{Column, column, row, slider, text};
use iced::{Element, Length};

use super::screens::{action, labeled, monitor, reset_line};
use super::theme::{self, fg2};
use super::{Main, Msg};
use crate::audio::{ECHO_MS, PITCH_MAX, Preset, ROBOT_HZ, VoiceFx};
use crate::config::Config;

pub fn panel<'a>(m: &'a Main, config: &'a Config) -> Option<Element<'a, Msg>> {
    if !config.voice_fx_on {
        return None;
    }
    let fx = config.voice_fx;
    let plain = VoiceFx::default();
    let chosen = Preset::of(fx);
    let presets = row(Preset::ALL.map(|p| {
        let style = if chosen == Some(p) {
            theme::primary
        } else {
            theme::outline
        };
        action(p.label(), Msg::VoiceFx(p.fx(), true), style)
    }))
    .spacing(8)
    .wrap()
    .vertical_spacing(8);
    let presets = column![
        presets,
        text(if chosen.is_some() {
            "Os presets só preenchem os controles abaixo."
        } else {
            "Personalizado."
        })
        .size(13)
        .color(fg2()),
    ]
    .spacing(6);
    let mut list = Column::new()
        .push(labeled("Presets", presets))
        .push(knob(
            "Tom",
            Some("Fino acima de zero, grosso abaixo."),
            (-f32::from(PITCH_MAX), f32::from(PITCH_MAX)),
            f32::from(fx.pitch),
            match fx.pitch {
                0 => "0 semitons".to_owned(),
                p => format!("{p:+} semitons"),
            },
            f32::from(plain.pitch),
            move |v| VoiceFx {
                pitch: v as i16,
                ..fx
            },
        ))
        .push(knob(
            "Robô",
            Some("Voz metálica, de modulação em anel."),
            (0.0, 100.0),
            f32::from(fx.robot),
            format!("{}%", fx.robot),
            f32::from(plain.robot),
            move |v| VoiceFx {
                robot: v as u8,
                ..fx
            },
        ));
    if fx.robot > 0 {
        list = list.push(knob(
            "Frequência do robô",
            Some("Mais grave zumbe, mais aguda soa como sino."),
            (f32::from(ROBOT_HZ.0), f32::from(ROBOT_HZ.1)),
            f32::from(fx.robot_hz),
            format!("{} Hz", fx.robot_hz),
            f32::from(plain.robot_hz),
            move |v| VoiceFx {
                robot_hz: v as u16,
                ..fx
            },
        ));
    }
    list = list
        .push(knob(
            "Rádio",
            Some("Fecha a voz na faixa do telefone e distorce de leve."),
            (0.0, 100.0),
            f32::from(fx.radio),
            format!("{}%", fx.radio),
            f32::from(plain.radio),
            move |v| VoiceFx {
                radio: v as u8,
                ..fx
            },
        ))
        .push(knob(
            "Eco",
            Some("Volume da primeira repetição."),
            (0.0, 100.0),
            f32::from(fx.echo),
            format!("{}%", fx.echo),
            f32::from(plain.echo),
            move |v| VoiceFx {
                echo: v as u8,
                ..fx
            },
        ));
    if fx.echo > 0 {
        list = list.push(knob(
            "Tempo do eco",
            None,
            (f32::from(ECHO_MS.0), f32::from(ECHO_MS.1)),
            f32::from(fx.echo_ms),
            format!("{} ms", fx.echo_ms),
            f32::from(plain.echo_ms),
            move |v| VoiceFx {
                echo_ms: v as u16,
                ..fx
            },
        ));
    }
    list = list
        .push(knob(
            "Reverb",
            Some("De sala, no começo, a caverna, no fim."),
            (0.0, 100.0),
            f32::from(fx.reverb),
            format!("{}%", fx.reverb),
            f32::from(plain.reverb),
            move |v| VoiceFx {
                reverb: v as u8,
                ..fx
            },
        ))
        .push(monitor(m));
    Some(list.spacing(14).padding([8, 0]).into())
}

/// Slider de um efeito, como os da aba Voz: grava ao soltar, e o "Padrão" volta só ele
/// ao neutro.
fn knob<'a>(
    label: &'a str,
    help: Option<&'a str>,
    (min, max): (f32, f32),
    value: f32,
    shown: String,
    neutral: f32,
    set: impl Fn(f32) -> VoiceFx + 'a,
) -> Element<'a, Msg> {
    let reset = (value != neutral).then(|| Msg::VoiceFx(set(neutral), true));
    labeled(
        label,
        column![
            slider(min..=max, value, move |v| Msg::VoiceFx(set(v), false))
                .step(1.0f32)
                .on_release(Msg::VolumeDone)
                .width(Length::Fill),
            reset_line(help, shown, reset),
        ]
        .spacing(2),
    )
}
