//! `text_input` の 1 フレームの重さ。長い文 (字幕 / 歌詞の 1 行) で、表示だけ・打鍵・カーソル置き・ドラッグ選択を測る。
//!
//! 打鍵とカーソル置きは毎回違う文にする (幅の cache が効くと、実際の「打った直後」の重さにならない)。

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use daw_ui_core::{Edit, FrameInput, Modifiers, PointerFrame, TextInputStyle, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

const SCREEN: PhysicalSize = PhysicalSize { width: 800, height: 600 };
const RECT: Rect = Rect { x: 10.0, y: 10.0, w: 400.0, h: 28.0 };

struct Field {
    host: UiHost<String>,
    scene: Scene,
    text: String,
    fonts: cosmic_text::FontSystem,
}

impl Field {
    fn new(chars: usize) -> Self {
        let text = "夜明けの街を abc 歩いて".chars().cycle().take(chars).collect();
        let fonts = daw_ui_renderer::fonts::new_font_system();
        Self { host: UiHost::no_redraw(), scene: Scene::new(), text, fonts }
    }

    fn frame(&mut self, input: FrameInput) {
        self.scene.clear();
        let style = TextInputStyle { select_all_on_focus: false, ..TextInputStyle::default() };
        let edits = self.host.frame_to_edits_with_fonts(&self.text, &mut self.scene, SCREEN, input, &mut self.fonts, |m, ui| {
            ui.text_input_at("field", RECT, m, &style, |new| Edit::mutate(move |m: &mut String| *m = new));
        });
        for e in edits {
            e.apply(&mut self.text);
        }
    }

    fn pointer(&mut self, x: f32, press: bool, release: bool) {
        self.frame(FrameInput {
            pointer: PointerFrame {
                pos: Some((x, 20.0)),
                primary_just_pressed: press,
                primary_just_released: release,
                primary_pressed: !release,
                ..PointerFrame::default()
            },
            ..FrameInput::default()
        });
    }

    fn key(&mut self, key: PhysicalKey, text: Option<&str>, modifiers: Modifiers) {
        let ev = KeyEvent { state: ElementState::Pressed, text: text.map(Into::into), physical_key: key, repeat: false };
        let pointer = PointerFrame { modifiers, ..PointerFrame::default() };
        self.frame(FrameInput { pointer, keyboard: vec![ev], ..FrameInput::default() });
    }
}

fn bench(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("text_input");
    for chars in [20, 500] {
        let mut field = Field::new(chars);
        field.pointer(200.0, true, true);
        group.bench_function(format!("focused_idle/{chars}"), |b| b.iter(|| field.frame(black_box(FrameInput::default()))));

        let mut field = Field::new(chars);
        field.pointer(200.0, true, true);
        let mut n = 0_u32;
        group.bench_function(format!("type_a_char/{chars}"), |b| {
            b.iter(|| {
                n += 1;
                // 直前に打った字を選んで打ち換える (文の長さが保たれ、文は毎回新しい)。
                let typed = char::from_u32(0x4E00 + n % 20_000).unwrap_or('一').to_string();
                field.key(PhysicalKey::ArrowLeft, None, Modifiers { shift: true, ..Modifiers::default() });
                field.key(PhysicalKey::Other(0), Some(&typed), Modifiers::default());
            });
        });

        let mut field = Field::new(chars);
        field.pointer(200.0, true, true);
        group.bench_function(format!("first_click/{chars}"), |b| {
            // 幅の cache を持たない host で押す (フォントは読み終えたものを使い回す)。
            b.iter(|| {
                field.host = UiHost::no_redraw();
                field.pointer(200.0, true, true);
            });
        });

        let mut field = Field::new(chars);
        field.pointer(50.0, true, false);
        let mut x = 0.0_f32;
        group.bench_function(format!("drag_select/{chars}"), |b| {
            b.iter(|| {
                x = (x + 7.0) % 300.0;
                field.pointer(50.0 + x, false, false);
            });
        });
    }
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(10)
        .warm_up_time(std::time::Duration::from_millis(300))
        .measurement_time(std::time::Duration::from_secs(1));
    targets = bench
}
criterion_main!(benches);
