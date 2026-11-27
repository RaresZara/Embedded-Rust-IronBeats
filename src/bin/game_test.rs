#![no_std]
#![no_main]

use defmt_rtt as _; 
use panic_probe as _;
use core::fmt::Write; 
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering}; 

use embedded_hal::Pwm; 
use embassy_executor::Spawner;
use embassy_stm32::gpio::{Input, Level, Output, OutputType, Pull, Speed}; 
use embassy_stm32::spi::{Config, Spi};
use embassy_stm32::time::{hz, mhz}; 
use embassy_stm32::timer::simple_pwm::{PwmPin, SimplePwm}; 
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

struct NoteEvent { timestamp: u64, button_id: u8, frequency: u32 }

const SONG: [NoteEvent; 12] = [
    NoteEvent { timestamp: 2000, button_id: 0, frequency: 329 },
    NoteEvent { timestamp: 3000, button_id: 1, frequency: 392 },
    NoteEvent { timestamp: 4000, button_id: 2, frequency: 440 },
    NoteEvent { timestamp: 5000, button_id: 1, frequency: 392 },
    NoteEvent { timestamp: 6000, button_id: 0, frequency: 329 }, 
    NoteEvent { timestamp: 6800, button_id: 0, frequency: 329 }, 
    NoteEvent { timestamp: 7800, button_id: 1, frequency: 392 },
    NoteEvent { timestamp: 8600, button_id: 2, frequency: 523 }, 
    NoteEvent { timestamp: 9400, button_id: 2, frequency: 523 }, 
    NoteEvent { timestamp: 10400, button_id: 1, frequency: 440 },
    NoteEvent { timestamp: 11400, button_id: 0, frequency: 392 },
    NoteEvent { timestamp: 12400, button_id: 0, frequency: 440 },
];
const FALL_TIME_MS: u64 = 1000; 

struct ButtonPressMsg { btn_id: u8, timestamp: u64 }
struct PlaySoundMsg { btn_id: u8, frequency: u32 }

#[derive(Clone, Copy)]
pub enum JoyCommand { Up, Down, Click }

pub enum OledMessage {
    Menu(u8), 
    Countdown(u8),
    Leaderboard([u32; 6], u8), 
    UpdateScore(u32),
    GameOver(u32),
}

static BUTTON_CHAN: SyncChannel<ThreadModeRawMutex, ButtonPressMsg, 8> = SyncChannel::new();
static SOUND_CHAN: SyncChannel<ThreadModeRawMutex, PlaySoundMsg, 8> = SyncChannel::new();
static OLED_CHAN: SyncChannel<ThreadModeRawMutex, OledMessage, 4> = SyncChannel::new();
static JOY_CHAN: SyncChannel<ThreadModeRawMutex, JoyCommand, 4> = SyncChannel::new();


#[embassy_executor::task]
async fn button_monitor_task(btn_0: Input<'static>, btn_1: Input<'static>, btn_2: Input<'static>, absolute_start: Instant) {
    let mut last_press = [Instant::now(); 3];
    let lockout = Duration::from_millis(200);

    loop {
        if GAME_STATE.load(Ordering::Relaxed) == 1 {
            let now = Instant::now();
            let current_ms = absolute_start.elapsed().as_millis() as u64;
            let game_start_ms = START_TIME_MS.load(Ordering::Relaxed) as u64;
            let elapsed = if current_ms > game_start_ms { current_ms - game_start_ms } else { 0 };

            if btn_0.is_low() && now.duration_since(last_press[0]) >= lockout {
                last_press[0] = now; BUTTON_CHAN.send(ButtonPressMsg { btn_id: 0, timestamp: elapsed }).await;
            }
            if btn_1.is_low() && now.duration_since(last_press[1]) >= lockout {
                last_press[1] = now; BUTTON_CHAN.send(ButtonPressMsg { btn_id: 1, timestamp: elapsed }).await;
            }
            if btn_2.is_low() && now.duration_since(last_press[2]) >= lockout {
                last_press[2] = now; BUTTON_CHAN.send(ButtonPressMsg { btn_id: 2, timestamp: elapsed }).await;
            }
        }
        Timer::after_millis(2).await;
    }
}


#[embassy_executor::task]
async fn buzzer_controller_task(mut pwm: SimplePwm<'static, TIM3>, absolute_start: Instant) {
    let mut active_buzzer: Option<PwmChannel> = None;
    let mut stop_time = 0;

    loop {
        let elapsed = absolute_start.elapsed().as_millis() as u64;
        if let Some(ch) = active_buzzer {
            if elapsed >= stop_time { pwm.disable(ch); active_buzzer = None; }
        }

        if let Ok(cmd) = SOUND_CHAN.try_receive() {
            pwm.set_frequency(hz(cmd.frequency));
            let channel = match cmd.btn_id { 0 => PwmChannel::Ch1, 1 => PwmChannel::Ch3, _ => PwmChannel::Ch4 };
            pwm.set_duty(channel, pwm.get_max_duty() / 2);
            pwm.enable(channel);
            active_buzzer = Some(channel);
            stop_time = elapsed + 150;
        }
        Timer::after_millis(2).await;
    }
}


#[embassy_executor::task]
async fn game_engine_task(absolute_start: Instant) {
    let mut target_index = 0;
    let mut total_score: u32 = 0;
    let mut menu_selection: u8 = 0; 
    
    let mut top_scores: [u32; 6] = [0; 6];
    let mut leaderboard_scroll: u8 = 0;
    
    let mut countdown_val = 3;
    let mut last_countdown_tick = 0;
    
    OLED_CHAN.send(OledMessage::Menu(menu_selection)).await;

    loop {
        let state = GAME_STATE.load(Ordering::Relaxed);

        if state == 0 {
            if let Ok(cmd) = JOY_CHAN.try_receive() {
                match cmd {
                    JoyCommand::Up => { if menu_selection > 0 { menu_selection -= 1; } }
                    JoyCommand::Down => { if menu_selection < 1 { menu_selection += 1; } }
                    JoyCommand::Click => {
                        if menu_selection == 0 {
                            countdown_val = 3;
                            last_countdown_tick = absolute_start.elapsed().as_millis() as u64;
                            GAME_STATE.store(3, Ordering::Relaxed);
                            OLED_CHAN.send(OledMessage::Countdown(countdown_val)).await;
                            countdown_val -= 1;
                        } else {
                            leaderboard_scroll = 0;
                            GAME_STATE.store(4, Ordering::Relaxed);
                            OLED_CHAN.send(OledMessage::Leaderboard(top_scores, leaderboard_scroll)).await;
                        }
                    }
                }
                if GAME_STATE.load(Ordering::Relaxed) == 0 { 
                    OLED_CHAN.send(OledMessage::Menu(menu_selection)).await; 
                }
            }
        } 
        else if state == 3 {
            let current_ms = absolute_start.elapsed().as_millis() as u64;
            if current_ms - last_countdown_tick >= 1000 {
                last_countdown_tick = current_ms;
                
                if countdown_val == 0 {
                    OLED_CHAN.send(OledMessage::Countdown(0)).await;
                    Timer::after_millis(500).await;
                    
                    target_index = 0;
                    total_score = 0;
                    
                    while let Ok(_) = BUTTON_CHAN.try_receive() {}

                    START_TIME_MS.store(absolute_start.elapsed().as_millis() as u32, Ordering::Relaxed);
                    GAME_STATE.store(1, Ordering::Relaxed);
                    OLED_CHAN.send(OledMessage::UpdateScore(0)).await;
                } else {
                    OLED_CHAN.send(OledMessage::Countdown(countdown_val)).await;
                    countdown_val -= 1;
                }
            }
        }
        else if state == 1 {
            let current_ms = absolute_start.elapsed().as_millis() as u64;
            let game_start = START_TIME_MS.load(Ordering::Relaxed) as u64;
            let elapsed = if current_ms > game_start { current_ms - game_start } else { 0 };

            if target_index < SONG.len() {
                let target_note = &SONG[target_index];

                if elapsed > target_note.timestamp + 200 {
                    target_index += 1; 
                } else {
                    if let Ok(press) = BUTTON_CHAN.try_receive() {
                        let dist = (press.timestamp as i64 - target_note.timestamp as i64).abs();
                        
                        if dist > 350 {
                        } else {
                            if press.btn_id == target_note.button_id {
                                SOUND_CHAN.send(PlaySoundMsg { btn_id: target_note.button_id, frequency: target_note.frequency }).await;
                                if dist <= 100 { total_score += 100; } 
                                else { total_score += 50; } 
                                
                                OLED_CHAN.send(OledMessage::UpdateScore(total_score)).await;
                                target_index += 1;
                            } else {
                                target_index += 1;
                            }
                        }
                    }
                }
            } else {
                for i in 0..6 {
                    if total_score > top_scores[i] {
                        for j in (i+1..6).rev() {
                            top_scores[j] = top_scores[j-1];
                        }
                        top_scores[i] = total_score;
                        break;
                    }
                }
                OLED_CHAN.send(OledMessage::GameOver(total_score)).await;
                GAME_STATE.store(2, Ordering::Relaxed); 
            }
        }
        else if state == 4 {
            if let Ok(cmd) = JOY_CHAN.try_receive() {
                match cmd {
                    JoyCommand::Up => {
                        if leaderboard_scroll > 0 {
                            leaderboard_scroll -= 1;
                            OLED_CHAN.send(OledMessage::Leaderboard(top_scores, leaderboard_scroll)).await;
                        }
                    }
                    JoyCommand::Down => {
                        if leaderboard_scroll < 3 {
                            leaderboard_scroll += 1;
                            OLED_CHAN.send(OledMessage::Leaderboard(top_scores, leaderboard_scroll)).await;
                        }
                    }
                    JoyCommand::Click => {
                        GAME_STATE.store(0, Ordering::Relaxed);
                        OLED_CHAN.send(OledMessage::Menu(menu_selection)).await;
                    }
                }
            }
        }
        else if state == 2 {
            if let Ok(JoyCommand::Click) = JOY_CHAN.try_receive() {
                GAME_STATE.store(0, Ordering::Relaxed);
                OLED_CHAN.send(OledMessage::Menu(menu_selection)).await;
            }
        }
        
        Timer::after_millis(2).await;
    }
}


#[embassy_executor::task]
async fn oled_display_task(spi: Spi<'static, Blocking, SpiMaster>, dc: Output<'static>, cs: Output<'static>, mut res: Output<'static>) {
    let mut display: GraphicsMode<_> = Builder::new().connect_spi(spi, dc, cs).into();
    display.reset(&mut res, &mut embassy_time::Delay).unwrap();
    display.init().unwrap();
    display.flush().unwrap(); 

    let text_style = MonoTextStyleBuilder::new().font(&FONT_6X10).text_color(BinaryColor::On).build();

    loop {
        let msg = OLED_CHAN.receive().await;
        display.clear(); 
        
        match msg {
            OledMessage::Menu(selected) => {
                Text::new("=== IRONBEATS ===", Point::new(15, 10), text_style).draw(&mut display).unwrap();
                
                let cursor_y = if selected == 0 { 30 } else { 45 };
                Text::new(">", Point::new(20, cursor_y), text_style).draw(&mut display).unwrap();
                
                Text::new("Play", Point::new(35, 30), text_style).draw(&mut display).unwrap();
                Text::new("Scores", Point::new(35, 45), text_style).draw(&mut display).unwrap();
            }
            OledMessage::Countdown(val) => {
                if val == 0 {
                    Text::new("GO!", Point::new(55, 35), text_style).draw(&mut display).unwrap();
                } else {
                    let mut num_str: String<4> = String::new();
                    write!(num_str, "{}", val).unwrap();
                    Text::new(&num_str, Point::new(60, 35), text_style).draw(&mut display).unwrap();
                }
            }
            OledMessage::Leaderboard(scores, scroll) => {
                Text::new("=== TOP 6 ===", Point::new(25, 10), text_style).draw(&mut display).unwrap();
                
                for i in 0..3 {
                    let index = scroll as usize + i;
                    let mut score_line: String<32> = String::new();
                    write!(score_line, "{}. {}", index + 1, scores[index]).unwrap();
                    Text::new(&score_line, Point::new(30, 25 + (i as i32 * 15)), text_style).draw(&mut display).unwrap();
                }
                
                if scroll > 0 {
                    Text::new("^", Point::new(10, 25), text_style).draw(&mut display).unwrap();
                }
                if scroll < 3 {
                    Text::new("v", Point::new(10, 55), text_style).draw(&mut display).unwrap();
                }
            }
            OledMessage::UpdateScore(score) => {
                Text::new("CURRENT SCORE:", Point::new(20, 20), text_style).draw(&mut display).unwrap();
                let mut score_str: String<16> = String::new();
                write!(score_str, "{}", score).unwrap();
                Text::new(&score_str, Point::new(55, 40), text_style).draw(&mut display).unwrap();
            }
            OledMessage::GameOver(final_score) => {
                Text::new("GAME OVER", Point::new(35, 20), text_style).draw(&mut display).unwrap();
                Text::new("Final Score:", Point::new(25, 40), text_style).draw(&mut display).unwrap();
                
                let mut score_str: String<16> = String::new();
                write!(score_str, "{}", final_score).unwrap();
                Text::new(&score_str, Point::new(55, 55), text_style).draw(&mut display).unwrap();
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

    let buzz1_pin = PwmPin::new(p.PC6, OutputType::PushPull);
    let buzz2_pin = PwmPin::new(p.PC8, OutputType::PushPull);
    let buzz3_pin = PwmPin::new(p.PC9, OutputType::PushPull);
    let pwm = SimplePwm::new(p.TIM3, Some(buzz1_pin), None, Some(buzz2_pin), Some(buzz3_pin), hz(440), Default::default());

    let mut spi3_config = Config::default();
    spi3_config.frequency = mhz(10); 
    let spi3 = Spi::new_blocking_txonly(p.SPI3, p.PC10, p.PC12, spi3_config);
    let cs_oled = Output::new(p.PD2, Level::High, Speed::High); 
    let dc_oled = Output::new(p.PG2, Level::Low, Speed::High);
    let res_oled = Output::new(p.PG3, Level::High, Speed::High);

    spawner.spawn(button_monitor_task(btn_0, btn_1, btn_2, absolute_start).unwrap());
    spawner.spawn(buzzer_controller_task(pwm, absolute_start).unwrap());
    spawner.spawn(game_engine_task(absolute_start).unwrap());
    spawner.spawn(oled_display_task(spi3, dc_oled, cs_oled, res_oled).unwrap());
    
    let mut spi1_config = Config::default();
    spi1_config.frequency = mhz(1); 
    let spi1_bus = Spi::new_blocking_txonly(p.SPI1, p.PA5, p.PA7, spi1_config);
    let cs_matrix = Output::new(p.PA4, Level::High, Speed::High);
    let spi_device = embedded_hal_bus::spi::ExclusiveDevice::new_no_delay(spi1_bus, cs_matrix);
    
    let mut matrix = MAX7219::from_spi(4, spi_device).unwrap();
    matrix.power_on().unwrap();
    for m in 0..4 {
        matrix.set_intensity(m, 5).unwrap(); 
        matrix.clear_display(m).unwrap();    
    }

    let mut game_board: [u32; 8] = [0; 8];
    let mut adc = Adc::new(p.ADC1);
    let joy_btn = Input::new(p.PB0, Pull::Up);
    
    let mut last_joy_cmd = Instant::now();
    let joy_debounce = Duration::from_millis(250);
    let mut matrix_is_clean = false;

    loop {
        let state = GAME_STATE.load(Ordering::Relaxed);

        if state == 0 || state == 2 || state == 4 {
            let now = Instant::now();
            if now.duration_since(last_joy_cmd) >= joy_debounce {
                let x_val = adc.blocking_read(&mut p.PA3, SampleTime::Cycles15);
                let y_val = adc.blocking_read(&mut p.PA6, SampleTime::Cycles15);
                let is_pressed = joy_btn.is_low();

                if y_val < 1500 || x_val < 1500 {
                    let _ = JOY_CHAN.try_send(JoyCommand::Down);
                    last_joy_cmd = now;
                } else if y_val > 2500 || x_val > 2500 {
                    let _ = JOY_CHAN.try_send(JoyCommand::Up);
                    last_joy_cmd = now;
                } else if is_pressed {
                    let _ = JOY_CHAN.try_send(JoyCommand::Click);
                    last_joy_cmd = now;
                }
            }
        }

        if state == 1 {
            matrix_is_clean = false; 

            let current_ms = absolute_start.elapsed().as_millis() as u64;
            let game_start = START_TIME_MS.load(Ordering::Relaxed) as u64;
            let elapsed = if current_ms > game_start { current_ms - game_start } else { 0 };

            for row in 0..8 { game_board[row] = 0; }

            for note in SONG.iter() {
                if elapsed + FALL_TIME_MS >= note.timestamp && elapsed <= note.timestamp + 200 {
                    let mut pos: i32 = -1; 
                    if elapsed <= note.timestamp {
                        let time_left = note.timestamp - elapsed;
                        pos = ((time_left * 31) / FALL_TIME_MS) as i32;
                    }

                    if pos >= 0 && pos <= 31 {
                        let mask = if pos == 31 { 1 << 31 } else { 3 << pos };
                        if note.button_id == 0 { game_board[0] |= mask; game_board[1] |= mask; } 
                        else if note.button_id == 1 { game_board[3] |= mask; game_board[4] |= mask; } 
                        else if note.button_id == 2 { game_board[6] |= mask; game_board[7] |= mask; }
                    }
                }
            }

            for m in 0..4 {
                let mut matrix_data = [0u8; 8];
                for row in 0..8 { matrix_data[row] = game_board[row].to_be_bytes()[m]; }
                matrix.write_raw(m, &matrix_data).unwrap();
            }
        } else {
            if !matrix_is_clean {
                for m in 0..4 { matrix.clear_display(m).unwrap(); }
                matrix_is_clean = true;
            }
        }
        
        Timer::after_millis(15).await; 
    }
}