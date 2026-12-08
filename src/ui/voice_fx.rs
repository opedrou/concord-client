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
    // "Padrão" volta só aquele slider ao neutro.
    let reset = |changed: bool, back: VoiceFx| changed.then_some(back);

    let mut list = Column::new()
        .push(labeled("Presets", presets))
        .push(knob(
            "Tom",
            Some("Acima de zero fica fino, abaixo fica grosso. Atrasa a voz até 15 ms."),
            (-f32::from(PITCH_MAX), f32::from(PITCH_MAX)),
            f32::from(fx.pitch),
            format!("{:+} semitons", fx.pitch),
            reset(
                fx.pitch != plain.pitch,
                VoiceFx {
                    pitch: plain.pitch,
                    ..fx
                },
            ),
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
            reset(
                fx.robot != plain.robot,
                VoiceFx {
                    robot: plain.robot,
                    ..fx
                },
            ),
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
            reset(
                fx.robot_hz != plain.robot_hz,
                VoiceFx {
                    robot_hz: plain.robot_hz,
                    ..fx
                },
            ),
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
            reset(
                fx.radio != plain.radio,
                VoiceFx {
                    radio: plain.radio,
                    ..fx
                },
            ),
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
            reset(
                fx.echo != plain.echo,
                VoiceFx {
                    echo: plain.echo,
                    ..fx
                },
            ),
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
            reset(
                fx.echo_ms != plain.echo_ms,
                VoiceFx {
                    echo_ms: plain.echo_ms,
                    ..fx
                },
            ),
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
            reset(
                fx.reverb != plain.reverb,
                VoiceFx {
                    reverb: plain.reverb,
                    ..fx
                },
            ),
            move |v| VoiceFx {
                reverb: v as u8,
                ..fx
            },
        ))
        .push(monitor(m));
    Some(list.spacing(14).padding([8, 0]).into())
}

/// Slider de um efeito, como os da aba Voz: grava ao soltar e tem o "Padrão".
fn knob<'a>(
    label: &'a str,
    help: Option<&'a str>,
    (min, max): (f32, f32),
    value: f32,
    shown: String,
    reset: Option<VoiceFx>,
    set: impl Fn(f32) -> VoiceFx + 'a,
) -> Element<'a, Msg> {
    labeled(
        label,
        column![
            slider(min..=max, value, move |v| Msg::VoiceFx(set(v), false))
                .step(1.0f32)
                .on_release(Msg::VolumeDone)
                .width(Length::Fill),
            reset_line(help, shown, reset.map(|fx| Msg::VoiceFx(fx, true))),
        ]
        .spacing(2),
    )
}
