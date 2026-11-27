#![no_std]
#![no_main]

use defmt_rtt as _;
use panic_probe as _;
use core::fmt::Write;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use embassy_executor::Spawner;
use embassy_stm32::gpio::{Input, Level, Output, OutputType, Pull, Speed};
use embassy_stm32::spi::{Config, Spi};
use embassy_stm32::time::{hz, mhz};
use embassy_stm32::timer::simple_pwm::{PwmPin, SimplePwm};
use embedded_hal::Pwm;
use embassy_time::{Duration, Instant, Timer};
use embassy_stm32::adc::{Adc, SampleTime};

use embassy_sync::blocking_mutex::raw::ThreadModeRawMutex;
use embassy_sync::channel::Channel as SyncChannel;
use embassy_stm32::timer::Channel as PwmChannel;

use embassy_stm32::peripherals::TIM3;
use embassy_stm32::mode::Blocking;
use embassy_stm32::spi::mode::Master as SpiMaster;

use max7219::MAX7219;

use embedded_graphics::{
    mono_font::{ascii::FONT_6X10, MonoTextStyleBuilder},
    pixelcolor::BinaryColor,
    prelude::*,
    text::Text,
};
use sh1106::{prelude::*, Builder};
use heapless::String;

static GAME_STATE: AtomicU8 = AtomicU8::new(0);
static START_TIME_MS: AtomicU32 = AtomicU32::new(0);
static CURRENT_DIFFICULTY: AtomicU8 = AtomicU8::new(1);

pub struct NoteEvent {
    pub timestamp: u64,
    pub button_id: u8,
    pub frequency: u32,
}

pub struct SongData {
    pub notes: &'static [NoteEvent],
    pub title: &'static str,
    pub fall_time_ms: u64,
    pub hit_window_perfect: u64,
    pub hit_window_good: u64,
}

const SONG_EASY: [NoteEvent; 10] = [
    NoteEvent { timestamp: 2000,  button_id: 0, frequency: 262 },
    NoteEvent { timestamp: 3500,  button_id: 1, frequency: 294 },
    NoteEvent { timestamp: 5000,  button_id: 2, frequency: 330 },
    NoteEvent { timestamp: 6500,  button_id: 1, frequency: 294 },
    NoteEvent { timestamp: 8000,  button_id: 0, frequency: 262 },
    NoteEvent { timestamp: 9500,  button_id: 2, frequency: 392 },
    NoteEvent { timestamp: 11000, button_id: 1, frequency: 349 },
    NoteEvent { timestamp: 12500, button_id: 0, frequency: 330 },
    NoteEvent { timestamp: 14000, button_id: 1, frequency: 294 },
    NoteEvent { timestamp: 15500, button_id: 0, frequency: 262 },
];

const SONG_MEDIUM: [NoteEvent; 12] = [
    NoteEvent { timestamp: 2000,  button_id: 0, frequency: 329 },
    NoteEvent { timestamp: 3000,  button_id: 1, frequency: 392 },
    NoteEvent { timestamp: 4000,  button_id: 2, frequency: 440 },
    NoteEvent { timestamp: 5000,  button_id: 1, frequency: 392 },
    NoteEvent { timestamp: 6000,  button_id: 0, frequency: 329 },
    NoteEvent { timestamp: 6800,  button_id: 0, frequency: 329 },
    NoteEvent { timestamp: 7800,  button_id: 1, frequency: 392 },
    NoteEvent { timestamp: 8600,  button_id: 2, frequency: 523 },
    NoteEvent { timestamp: 9400,  button_id: 2, frequency: 523 },
    NoteEvent { timestamp: 10400, button_id: 1, frequency: 440 },
    NoteEvent { timestamp: 11400, button_id: 0, frequency: 392 },
    NoteEvent { timestamp: 12400, button_id: 0, frequency: 440 },
];

const SONG_HARD: [NoteEvent; 16] = [
    NoteEvent { timestamp: 1000, button_id: 0, frequency: 523 },
    NoteEvent { timestamp: 1600, button_id: 1, frequency: 587 },
    NoteEvent { timestamp: 2200, button_id: 2, frequency: 659 },
    NoteEvent { timestamp: 2800, button_id: 0, frequency: 698 },
    NoteEvent { timestamp: 3400, button_id: 1, frequency: 784 },
    NoteEvent { timestamp: 3800, button_id: 2, frequency: 880 },
    NoteEvent { timestamp: 4200, button_id: 1, frequency: 784 },
    NoteEvent { timestamp: 4600, button_id: 0, frequency: 698 },
    NoteEvent { timestamp: 5000, button_id: 2, frequency: 659 },
    NoteEvent { timestamp: 5600, button_id: 1, frequency: 587 },
    NoteEvent { timestamp: 6200, button_id: 0, frequency: 523 },
    NoteEvent { timestamp: 6800, button_id: 2, frequency: 880 },
    NoteEvent { timestamp: 7400, button_id: 1, frequency: 784 },
    NoteEvent { timestamp: 7800, button_id: 0, frequency: 698 },
    NoteEvent { timestamp: 8200, button_id: 2, frequency: 659 },
    NoteEvent { timestamp: 8800, button_id: 0, frequency: 523 },
];

const SONGS: [SongData; 3] = [
    SongData {
        notes: &SONG_EASY,
        title: "Easy",
        fall_time_ms: 1500,
        hit_window_perfect: 150,
        hit_window_good: 400,
    },
    SongData {
        notes: &SONG_MEDIUM,
        title: "Medium",
        fall_time_ms: 1000,
        hit_window_perfect: 100,
        hit_window_good: 300,
    },
    SongData {
        notes: &SONG_HARD,
        title: "Hard",
        fall_time_ms: 700,
        hit_window_perfect: 75,
        hit_window_good: 200,
    },
];

struct ButtonPressMsg { btn_id: u8, timestamp: u64 }
struct PlaySoundMsg   { btn_id: u8, frequency: u32 }

#[derive(Clone, Copy)]
pub enum JoyCommand { Up, Down, Click }

#[derive(Clone, Copy, PartialEq)]
pub enum HitQuality { Perfect, Good, Miss }

pub enum OledMessage {
    Menu(u8),
    DifficultySelect(u8),
    Countdown(u8),
    UpdateScore(u32, HitQuality),
    GameOver(u32, u32),
    Leaderboard([[u32; 6]; 3], u8, u8),
}

static BUTTON_CHAN: SyncChannel<ThreadModeRawMutex, ButtonPressMsg, 8> = SyncChannel::new();
static SOUND_CHAN:  SyncChannel<ThreadModeRawMutex, PlaySoundMsg,   8> = SyncChannel::new();
static OLED_CHAN:   SyncChannel<ThreadModeRawMutex, OledMessage,    4> = SyncChannel::new();
static JOY_CHAN:    SyncChannel<ThreadModeRawMutex, JoyCommand,     4> = SyncChannel::new();

#[embassy_executor::task]
async fn button_monitor_task(
    btn_0: Input<'static>,
    btn_1: Input<'static>,
    btn_2: Input<'static>,
    absolute_start: Instant,
) {
    let mut last_press = [Instant::now(); 3];
    let lockout = Duration::from_millis(150);

    loop {
        if GAME_STATE.load(Ordering::Relaxed) == 1 {
            let now = Instant::now();
            let current_ms = absolute_start.elapsed().as_millis() as u64;
            let game_start = START_TIME_MS.load(Ordering::Relaxed) as u64;
            let elapsed    = current_ms.saturating_sub(game_start);

            if btn_0.is_low() && now.duration_since(last_press[0]) >= lockout {
                last_press[0] = now;
                BUTTON_CHAN.send(ButtonPressMsg { btn_id: 0, timestamp: elapsed }).await;
            }
            if btn_1.is_low() && now.duration_since(last_press[1]) >= lockout {
                last_press[1] = now;
                BUTTON_CHAN.send(ButtonPressMsg { btn_id: 1, timestamp: elapsed }).await;
            }
            if btn_2.is_low() && now.duration_since(last_press[2]) >= lockout {
                last_press[2] = now;
                BUTTON_CHAN.send(ButtonPressMsg { btn_id: 2, timestamp: elapsed }).await;
            }
        }
        Timer::after_micros(1_000).await;
    }
}

#[embassy_executor::task]
async fn buzzer_controller_task(mut pwm: SimplePwm<'static, TIM3>, absolute_start: Instant) {
    let mut active_channel: Option<PwmChannel> = None;
    let mut stop_time: u64 = 0;

    loop {
        let elapsed = absolute_start.elapsed().as_millis() as u64;

        if let Some(ch) = active_channel {
            if elapsed >= stop_time {
                pwm.disable(ch);
                active_channel = None;
            }
        }

        let mut latest: Option<PlaySoundMsg> = None;
        while let Ok(cmd) = SOUND_CHAN.try_receive() {
            latest = Some(cmd);
        }

        if let Some(cmd) = latest {
            if let Some(ch) = active_channel {
                pwm.disable(ch);
            }
            let channel = match cmd.btn_id {
                0 => PwmChannel::Ch1,
                1 => PwmChannel::Ch3,
                _ => PwmChannel::Ch4,
            };
            pwm.set_frequency(hz(cmd.frequency));
            pwm.set_duty(channel, pwm.get_max_duty() / 2);
            pwm.enable(channel);
            active_channel = Some(channel);
            stop_time = elapsed + 180;
        }

        Timer::after_millis(1).await;
    }
}

#[embassy_executor::task]
async fn game_engine_task(absolute_start: Instant) {
    let mut target_index: usize = 0;
    let mut total_score:  u32   = 0;
    let mut max_possible: u32   = 0;
    let mut menu_selection: u8  = 0;
    let mut diff_selection: u8  = 1;

    let mut top_scores: [[u32; 6]; 3] = [[0; 6]; 3];
    let mut lb_diff:   u8 = 1;
    let mut lb_scroll: u8 = 0;

    let mut countdown_val:       u8  = 3;
    let mut last_countdown_tick: u64 = 0;

    OLED_CHAN.send(OledMessage::Menu(menu_selection)).await;

    loop {
        let state = GAME_STATE.load(Ordering::Relaxed);

        match state {
            0 => {
                if let Ok(cmd) = JOY_CHAN.try_receive() {
                    match cmd {
                        JoyCommand::Up   => { if menu_selection > 0 { menu_selection -= 1; } }
                        JoyCommand::Down => { if menu_selection < 1 { menu_selection += 1; } }
                        JoyCommand::Click => {
                            if menu_selection == 0 {
                                diff_selection = CURRENT_DIFFICULTY.load(Ordering::Relaxed);
                                GAME_STATE.store(5, Ordering::Relaxed);
                                OLED_CHAN.send(OledMessage::DifficultySelect(diff_selection)).await;
                            } else {
                                lb_diff   = CURRENT_DIFFICULTY.load(Ordering::Relaxed);
                                lb_scroll = 0;
                                GAME_STATE.store(4, Ordering::Relaxed);
                                OLED_CHAN.send(OledMessage::Leaderboard(top_scores, lb_diff, lb_scroll)).await;
                            }
                            continue;
                        }
                    }
                    OLED_CHAN.send(OledMessage::Menu(menu_selection)).await;
                }
            }

            5 => {
                if let Ok(cmd) = JOY_CHAN.try_receive() {
                    match cmd {
                        JoyCommand::Up   => { if diff_selection > 0 { diff_selection -= 1; } }
                        JoyCommand::Down => { if diff_selection < 2 { diff_selection += 1; } }
                        JoyCommand::Click => {
                            CURRENT_DIFFICULTY.store(diff_selection, Ordering::Relaxed);
                            countdown_val       = 3;
                            last_countdown_tick = absolute_start.elapsed().as_millis() as u64;
                            GAME_STATE.store(3, Ordering::Relaxed);
                            OLED_CHAN.send(OledMessage::Countdown(countdown_val)).await;
                            countdown_val -= 1;
                            continue;
                        }
                    }
                    OLED_CHAN.send(OledMessage::DifficultySelect(diff_selection)).await;
                }
            }

            3 => {
                let now_ms = absolute_start.elapsed().as_millis() as u64;
                if now_ms - last_countdown_tick >= 1000 {
                    last_countdown_tick = now_ms;

                    if countdown_val == 0 {
                        OLED_CHAN.send(OledMessage::Countdown(0)).await;
                        Timer::after_millis(500).await;

                        let diff = CURRENT_DIFFICULTY.load(Ordering::Relaxed) as usize;
                        target_index = 0;
                        total_score  = 0;
                        max_possible = SONGS[diff].notes.len() as u32 * 100;

                        while let Ok(_) = BUTTON_CHAN.try_receive() {}

                        START_TIME_MS.store(absolute_start.elapsed().as_millis() as u32, Ordering::Relaxed);
                        GAME_STATE.store(1, Ordering::Relaxed);
                        OLED_CHAN.send(OledMessage::UpdateScore(0, HitQuality::Miss)).await;
                    } else {
                        OLED_CHAN.send(OledMessage::Countdown(countdown_val)).await;
                        countdown_val -= 1;
                    }
                }
            }

            1 => {
                let diff_idx   = CURRENT_DIFFICULTY.load(Ordering::Relaxed) as usize;
                let song       = &SONGS[diff_idx];
                let now_ms     = absolute_start.elapsed().as_millis() as u64;
                let game_start = START_TIME_MS.load(Ordering::Relaxed) as u64;
                let elapsed    = now_ms.saturating_sub(game_start);

                if target_index < song.notes.len() {
                    let note          = &song.notes[target_index];
                    let miss_deadline = note.timestamp + song.hit_window_good;

                    if elapsed > miss_deadline {
                        target_index += 1;
                    } else if let Ok(press) = BUTTON_CHAN.try_receive() {
                        let dist = (press.timestamp as i64 - note.timestamp as i64).unsigned_abs();

                        if dist <= song.hit_window_good {
                            if press.btn_id == note.button_id {
                                SOUND_CHAN.send(PlaySoundMsg {
                                    btn_id: note.button_id,
                                    frequency: note.frequency,
                                }).await;

                                let (pts, quality) = if dist <= song.hit_window_perfect {
                                    (100, HitQuality::Perfect)
                                } else {
                                    (50, HitQuality::Good)
                                };
                                total_score += pts;
                                OLED_CHAN.send(OledMessage::UpdateScore(total_score, quality)).await;
                            }
                            target_index += 1;
                        }
                    }
                } else {
                    let diff  = CURRENT_DIFFICULTY.load(Ordering::Relaxed) as usize;
                    let board = &mut top_scores[diff];
                    for i in 0..6 {
                        if total_score > board[i] {
                            for j in (i + 1..6).rev() { board[j] = board[j - 1]; }
                            board[i] = total_score;
                            break;
                        }
                    }
                    OLED_CHAN.send(OledMessage::GameOver(total_score, max_possible)).await;
                    GAME_STATE.store(2, Ordering::Relaxed);
                }
            }

            2 => {
                if let Ok(JoyCommand::Click) = JOY_CHAN.try_receive() {
                    GAME_STATE.store(0, Ordering::Relaxed);
                    OLED_CHAN.send(OledMessage::Menu(menu_selection)).await;
                }
            }

            4 => {
                if let Ok(cmd) = JOY_CHAN.try_receive() {
                    let mut changed = true;
                    match cmd {
                        JoyCommand::Up => {
                            if lb_scroll > 0 {
                                lb_scroll -= 1;
                            } else if lb_diff > 0 {
                                lb_diff  -= 1;
                                lb_scroll = 3;
                            } else {
                                changed = false;
                            }
                        }
                        JoyCommand::Down => {
                            if lb_scroll < 3 {
                                lb_scroll += 1;
                            } else if lb_diff < 2 {
                                lb_diff  += 1;
                                lb_scroll = 0;
                            } else {
                                changed = false;
                            }
                        }
                        JoyCommand::Click => {
                            GAME_STATE.store(0, Ordering::Relaxed);
                            OLED_CHAN.send(OledMessage::Menu(menu_selection)).await;
                            changed = false;
                        }
                    }
                    if changed {
                        OLED_CHAN.send(OledMessage::Leaderboard(top_scores, lb_diff, lb_scroll)).await;
                    }
                }
            }

            _ => {}
        }

        Timer::after_millis(2).await;
    }
}

#[embassy_executor::task]
async fn oled_display_task(
    spi: Spi<'static, Blocking, SpiMaster>,
    dc:  Output<'static>,
    cs:  Output<'static>,
    mut res: Output<'static>,
) {
    let mut display: GraphicsMode<_> = Builder::new().connect_spi(spi, dc, cs).into();
    display.reset(&mut res, &mut embassy_time::Delay).unwrap();
    display.init().unwrap();
    display.flush().unwrap();

    let style = MonoTextStyleBuilder::new()
        .font(&FONT_6X10)
        .text_color(BinaryColor::On)
        .build();

    loop {
        let msg = OLED_CHAN.receive().await;
        display.clear();

        match msg {
            OledMessage::Menu(sel) => {
                Text::new("=== IRONBEATS ===", Point::new(7, 10), style).draw(&mut display).unwrap();
                let cy = if sel == 0 { 30 } else { 45 };
                Text::new(">",           Point::new(15, cy), style).draw(&mut display).unwrap();
                Text::new("Play",        Point::new(28, 30), style).draw(&mut display).unwrap();
                Text::new("Leaderboard", Point::new(28, 45), style).draw(&mut display).unwrap();
            }

            OledMessage::DifficultySelect(sel) => {
                Text::new("- Select Mode -", Point::new(12, 8), style).draw(&mut display).unwrap();
                let entries = [("Easy", "1.5s fall"), ("Medium", "1.0s fall"), ("Hard", "0.7s fall")];
                for (i, (name, hint)) in entries.iter().enumerate() {
                    let y = 22 + i as i32 * 14;
                    if sel as usize == i {
                        Text::new(">", Point::new(5, y), style).draw(&mut display).unwrap();
                    }
                    Text::new(name, Point::new(20, y), style).draw(&mut display).unwrap();
                    Text::new(hint, Point::new(68, y), style).draw(&mut display).unwrap();
                }
            }

            OledMessage::Countdown(val) => {
                if val == 0 {
                    Text::new("    GO!", Point::new(30, 30), style).draw(&mut display).unwrap();
                } else {
                    Text::new("GET READY...", Point::new(18, 20), style).draw(&mut display).unwrap();
                    let mut s: String<4> = String::new();
                    write!(s, "{}", val).unwrap();
                    Text::new(&s, Point::new(59, 44), style).draw(&mut display).unwrap();
                }
            }

            OledMessage::UpdateScore(score, quality) => {
                Text::new("Score:", Point::new(5, 14), style).draw(&mut display).unwrap();
                let mut ss: String<16> = String::new();
                write!(ss, "{}", score).unwrap();
                Text::new(&ss, Point::new(50, 14), style).draw(&mut display).unwrap();

                let q_str = match quality {
                    HitQuality::Perfect => "** PERFECT **",
                    HitQuality::Good    => "   Good",
                    HitQuality::Miss    => "",
                };
                if !q_str.is_empty() {
                    Text::new(q_str, Point::new(8, 40), style).draw(&mut display).unwrap();
                }
            }

            OledMessage::GameOver(final_score, max_score) => {
                Text::new("-- GAME OVER --", Point::new(10, 8), style).draw(&mut display).unwrap();

                let mut line1: String<24> = String::new();
                write!(line1, "Score: {}", final_score).unwrap();
                Text::new(&line1, Point::new(18, 26), style).draw(&mut display).unwrap();

                let pct = if max_score > 0 { (final_score * 100) / max_score } else { 0 };
                let mut line2: String<16> = String::new();
                write!(line2, "Acc:   {}%", pct).unwrap();
                Text::new(&line2, Point::new(18, 40), style).draw(&mut display).unwrap();

                Text::new("[click to menu]", Point::new(5, 56), style).draw(&mut display).unwrap();
            }

            OledMessage::Leaderboard(scores, diff, scroll) => {
                let headers = ["Easy TOP 6", "Medium TOP 6", "Hard TOP 6"];
                Text::new(headers[diff as usize], Point::new(18, 8), style).draw(&mut display).unwrap();

                for i in 0..3usize {
                    let rank = scroll as usize + i;
                    let y    = 22 + i as i32 * 14;
                    let mut line: String<24> = String::new();
                    write!(line, "{}.  {}", rank + 1, scores[diff as usize][rank]).unwrap();
                    Text::new(&line, Point::new(22, y), style).draw(&mut display).unwrap();
                }

                if scroll > 0 { Text::new("^", Point::new(5, 22), style).draw(&mut display).unwrap(); }
                if scroll < 3 { Text::new("v", Point::new(5, 50), style).draw(&mut display).unwrap(); }
                if diff < 2   { Text::new(">", Point::new(118, 35), style).draw(&mut display).unwrap(); }
                if diff > 0   { Text::new("<", Point::new(2,   35), style).draw(&mut display).unwrap(); }
            }
        }

        display.flush().unwrap();
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut p = embassy_stm32::init(Default::default());
    let absolute_start = Instant::now();

    let btn_0 = Input::new(p.PF15, Pull::Up);
    let btn_1 = Input::new(p.PF13, Pull::Up);
    let btn_2 = Input::new(p.PF12, Pull::Up);

    let buzz1 = PwmPin::new(p.PC6, OutputType::PushPull);
    let buzz2 = PwmPin::new(p.PC8, OutputType::PushPull);
    let buzz3 = PwmPin::new(p.PC9, OutputType::PushPull);
    let pwm = SimplePwm::new(
        p.TIM3,
        Some(buzz1), None, Some(buzz2), Some(buzz3),
        hz(440),
        Default::default(),
    );

    let mut spi3_cfg = Config::default();
    spi3_cfg.frequency = mhz(10);
    let spi3    = Spi::new_blocking_txonly(p.SPI3, p.PC10, p.PC12, spi3_cfg);
    let cs_oled = Output::new(p.PD2, Level::High, Speed::High);
    let dc_oled = Output::new(p.PG2, Level::Low,  Speed::High);
    let rs_oled = Output::new(p.PG3, Level::High, Speed::High);

    spawner.spawn(button_monitor_task(btn_0, btn_1, btn_2, absolute_start).unwrap());
    spawner.spawn(buzzer_controller_task(pwm, absolute_start).unwrap());
    spawner.spawn(game_engine_task(absolute_start).unwrap());
    spawner.spawn(oled_display_task(spi3, dc_oled, cs_oled, rs_oled).unwrap());

    let mut spi1_cfg = Config::default();
    spi1_cfg.frequency = mhz(2);
    let spi1      = Spi::new_blocking_txonly(p.SPI1, p.PA5, p.PA7, spi1_cfg);
    let cs_matrix = Output::new(p.PA4, Level::High, Speed::High);
    let spi_dev   = embedded_hal_bus::spi::ExclusiveDevice::new_no_delay(spi1, cs_matrix);

    let mut matrix = MAX7219::from_spi(4, spi_dev).unwrap();
    matrix.power_on().unwrap();
    for m in 0..4 {
        matrix.set_intensity(m, 5).unwrap();
        matrix.clear_display(m).unwrap();
    }

    let mut adc      = Adc::new(p.ADC1);
    let joy_btn      = Input::new(p.PB0, Pull::Up);
    let mut last_joy = Instant::now();
    let joy_debounce = Duration::from_millis(220);

    let mut game_board: [u32; 8] = [0; 8];
    let mut matrix_is_clean = false;

    loop {
        let state = GAME_STATE.load(Ordering::Relaxed);

        if matches!(state, 0 | 2 | 4 | 5) {
            let now = Instant::now();
            if now.duration_since(last_joy) >= joy_debounce {
                let x       = adc.blocking_read(&mut p.PA3, SampleTime::Cycles15);
                let y       = adc.blocking_read(&mut p.PA6, SampleTime::Cycles15);
                let pressed = joy_btn.is_low();

                let sent = if y < 1500 || x < 1500 {
                    JOY_CHAN.try_send(JoyCommand::Down).is_ok()
                } else if y > 2500 || x > 2500 {
                    JOY_CHAN.try_send(JoyCommand::Up).is_ok()
                } else if pressed {
                    JOY_CHAN.try_send(JoyCommand::Click).is_ok()
                } else {
                    false
                };

                if sent { last_joy = now; }
            }
        }

        if state == 1 {
            matrix_is_clean = false;

            let diff_idx   = CURRENT_DIFFICULTY.load(Ordering::Relaxed) as usize;
            let song       = &SONGS[diff_idx];
            let fall_time  = song.fall_time_ms;
            let now_ms     = absolute_start.elapsed().as_millis() as u64;
            let game_start = START_TIME_MS.load(Ordering::Relaxed) as u64;
            let elapsed    = now_ms.saturating_sub(game_start);

            game_board = [0u32; 8];

            for note in song.notes.iter() {
                let visible_start = note.timestamp.saturating_sub(fall_time);
                let visible_end   = note.timestamp + 300;

                if elapsed >= visible_start && elapsed <= visible_end {
                    let pos: i32 = if elapsed <= note.timestamp {
                        let time_left = note.timestamp - elapsed;
                        ((time_left * 31) / fall_time) as i32
                    } else {
                        0
                    };

                    if pos >= 0 && pos <= 31 {
                        let col  = pos.min(30) as u32;
                        let mask = 0b11u32 << col;

                        match note.button_id {
                            0 => { game_board[0] |= mask; game_board[1] |= mask; }
                            1 => { game_board[3] |= mask; game_board[4] |= mask; }
                            _ => { game_board[6] |= mask; game_board[7] |= mask; }
                        }
                    }
                }
            }

            for m in 0..4usize {
                let mut col_data = [0u8; 8];
                for row in 0..8 {
                    col_data[row] = game_board[row].to_be_bytes()[m];
                }
                matrix.write_raw(m, &col_data).unwrap();
            }
        } else {
            if !matrix_is_clean {
                for m in 0..4 { matrix.clear_display(m).unwrap(); }
                matrix_is_clean = true;
            }
        }

        Timer::after_millis(12).await;
    }
}