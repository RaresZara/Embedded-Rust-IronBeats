#![no_std]
#![no_main]

use defmt_rtt as _; 
use panic_probe as _;

use embassy_executor::Spawner;
use embassy_stm32::gpio::{Input, Level, Output, Pull, Speed};
use embassy_stm32::spi::{Config, Spi};
use embassy_stm32::time::mhz;
use embassy_time::{Duration, Instant, Timer}; 

use embedded_hal_bus::spi::ExclusiveDevice;
use max7219::MAX7219;

struct NoteEvent {
    timestamp: u64, 
    button_id: u8,  
    frequency: u32, 
}

const SONG: [NoteEvent; 6] = [
    NoteEvent { timestamp: 1000, button_id: 0, frequency: 440 }, 
    NoteEvent { timestamp: 1500, button_id: 2, frequency: 523 }, 
    NoteEvent { timestamp: 2000, button_id: 1, frequency: 659 }, 
    NoteEvent { timestamp: 2200, button_id: 1, frequency: 659 }, 
    NoteEvent { timestamp: 2400, button_id: 1, frequency: 659 }, 
    NoteEvent { timestamp: 3000, button_id: 0, frequency: 880 }, 
];

const FALL_TIME_MS: u64 = 320; 

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let p = embassy_stm32::init(Default::default());
    defmt::println!("Sistem pornit. Rulam matricea non-blocant!");

    let mut spi_config = Config::default();
    spi_config.frequency = mhz(1); 
    let spi_bus = Spi::new_blocking_txonly(p.SPI1, p.PA5, p.PA7, spi_config);
    let cs_pin = Output::new(p.PA4, Level::High, Speed::High);
    let spi_device = ExclusiveDevice::new_no_delay(spi_bus, cs_pin);
    let mut matrix = MAX7219::from_spi(4, spi_device).unwrap();

    matrix.power_on().unwrap();
    for m in 0..4 {
        matrix.set_intensity(m, 5).unwrap(); 
        matrix.clear_display(m).unwrap();    
    }

    let btn_lane_0 = Input::new(p.PF15, Pull::None);
    let btn_lane_1 = Input::new(p.PF13, Pull::None); 
    let btn_lane_2 = Input::new(p.PF12, Pull::None); 

    let mut game_board: [u32; 8] = [0; 8];
    let mut current_note_index = 0; 

    let start_time = Instant::now();
    let mut last_matrix_update = Instant::now();

    loop {
        let now = Instant::now();
        let elapsed_time = start_time.elapsed().as_millis() as u64;

        if now.duration_since(last_matrix_update) >= Duration::from_millis(10) {
            last_matrix_update = now;

            for row in 0..8 {
                game_board[row] = game_board[row] >> 1;
            }

            if current_note_index < SONG.len() {
                let next_note = &SONG[current_note_index];
                
                let spawn_time = if next_note.timestamp > FALL_TIME_MS {
                    next_note.timestamp - FALL_TIME_MS
                } else {
                    0
                };

                if elapsed_time >= spawn_time {
                    if next_note.button_id == 0 {
                        game_board[0] |= 0xC000_0000;
                        game_board[1] |= 0xC000_0000;
                    } else if next_note.button_id == 1 {
                        game_board[3] |= 0xC000_0000;
                        game_board[4] |= 0xC000_0000;
                    } else if next_note.button_id == 2 {
                        game_board[6] |= 0xC000_0000;
                        game_board[7] |= 0xC000_0000;
                    }

                    defmt::println!("Nota spawnata pe banda {} la timpul {} ms", next_note.button_id, elapsed_time);
                    current_note_index += 1;
                }
            }

            for m in 0..4 {
                let mut matrix_data = [0u8; 8];
                for row in 0..8 {
                    matrix_data[row] = game_board[row].to_be_bytes()[m]; 
                }
                matrix.write_raw(m, &matrix_data).unwrap();
            }
        }

        if btn_lane_0.is_low() {
            defmt::println!("Buton 1 (Banda 0) apasat la {} ms", elapsed_time);
        }
        if btn_lane_1.is_low() {
            defmt::println!("Buton 2 (Banda 1) apasat la {} ms", elapsed_time);
        }
        if btn_lane_2.is_low() {
            defmt::println!("Buton 3 (Banda 2) apasat la {} ms", elapsed_time);
        }

        Timer::after_millis(1).await;
    }
}