#![no_std]
#![no_main]

extern crate alloc;

use embassy_executor::Spawner;
use embassy_net::{tcp::TcpSocket, Config as NetConfig, Ipv4Address, Runner, StackResources};
use embassy_time::{Duration, Timer};
use esp_alloc as _;
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    rng::Rng,
    timer::timg::TimerGroup,
};
use esp_println::println;
use esp_radio::wifi::{
    sta::StationConfig, AuthenticationMethodConfig, Config as WifiConfig, Interface,
    WifiController,
};
use rust7_no_std::client::{S7Client, S7_AREA_DB};
use static_cell::StaticCell;

// Pass credentials at compile time:
// SSID="Deathstar" PASSWORD="your_password" cargo run --release
const SSID: &str = match option_env!("SSID") {
    Some(val) => val,
    None => "YOUR_WIFI_SSID",
};
const PASSWORD: &str = match option_env!("PASSWORD") {
    Some(val) => val,
    None => "YOUR_WIFI_PASSWORD",
};

// Siemens LOGO! IP and S7 Port
const PLC_IP: Ipv4Address = Ipv4Address::new(192, 168, 0, 2);
const S7_PORT: u16 = 102;

// Siemens LOGO! VM (DB1) Addresses
// Note: In Siemens LOGO!, V1246.0..1 and VW1118 are Network Inputs (NI / NAI)
// if written by the ESP32, or Network Outputs (NQ / NAQ) if read from LOGO!.
const LOGO_VM_DB: u16 = 1;
const DIGITAL_BYTE_ADDR: u16 = 1246; // V1246.0 and V1246.1
const ANALOG_WORD_ADDR: u16 = 1118;  // VW1118 (2 bytes: VB1118..VB1119)

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // 1. Initialize Heap (required by esp-radio Wi-Fi)
    esp_alloc::heap_allocator!(size: 72 * 1024);

    // 2. Start Embassy RTOS scheduler
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    // 3. Configure Wi-Fi Station
    let sta_config = StationConfig::default()
        .with_ssid(SSID.try_into().expect("Invalid SSID"))
        .with_authentication(AuthenticationMethodConfig::Wpa2Personal(
            PASSWORD.try_into().expect("Invalid Password"),
        ));

    let mut controller = WifiController::new(peripherals.WIFI, Default::default())
        .expect("Failed to create Wi-Fi controller");
    controller
        .set_config(&WifiConfig::Station(sta_config))
        .expect("Failed to set Wi-Fi config");

    let wifi_interface = Interface::station();

    // 4. Configure Embassy Network Stack with DHCP
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | (rng.random() as u64);

    static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
    let (stack, runner) = embassy_net::new(
        wifi_interface,
        NetConfig::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );

    // 5. Spawn background Wi-Fi and Network tasks
    spawner.spawn(wifi_connection(controller).expect("Failed to spawn wifi task"));
    spawner.spawn(net_task(runner).expect("Failed to spawn net task"));

    println!("Waiting for Wi-Fi link and DHCP IP...");
    stack.wait_config_up().await;
    if let Some(cfg) = stack.config_v4() {
        println!("Got IP address: {}", cfg.address);
    }

    // 6. Connect to Siemens LOGO! and run Read/Write loop
    let mut rx_buffer = [0u8; 1024];
    let mut tx_buffer = [0u8; 1024];

    loop {
        let mut socket = TcpSocket::new(stack, &mut rx_buffer, &mut tx_buffer);
        socket.set_timeout(Some(Duration::from_secs(3)));

        println!("Connecting TCP to Siemens LOGO! at {}:{}...", PLC_IP, S7_PORT);
        if let Err(e) = socket.connect((PLC_IP, S7_PORT)).await {
            println!("TCP connect failed: {:?}. Retrying in 3s...", e);
            Timer::after(Duration::from_secs(3)).await;
            continue;
        }

        let mut plc = S7Client::new();
        // LOGO! 0BA8/8.3/8.4 uses Rack 0, Slot 0 (or connect_tsap with local=0x0100, remote=0x0200)
        if let Err(e) = plc.connect_s71200_1500(socket).await {
            println!("S7 Handshake failed: {:?}. Retrying in 3s...", e);
            Timer::after(Duration::from_secs(3)).await;
            continue;
        }

        println!("Connected to Siemens LOGO! (PDU length: {})", plc.pdu_length);

        let mut digital_buf = [0u8; 1];
        let mut analog_buf = [0u8; 2];
        let mut cycle: u16 = 0;

        loop {
            cycle = cycle.wrapping_add(1);

            // --- 1. WRITE VALUES TO LOGO! VM (DB1) ---
            // Example: Toggle V1246.0 every cycle, set V1246.1 when cycle is even
            let write_bit_0 = (cycle % 2) == 1;
            let write_bit_1 = (cycle % 2) == 0;
            // Example: Write a ramp value (0..1000) to analog word VW1118
            let write_analog: i16 = ((cycle % 10) * 100) as i16;

            if let Err(e) = plc
                .write_bit(S7_AREA_DB, LOGO_VM_DB, DIGITAL_BYTE_ADDR, 0, write_bit_0)
                .await
            {
                println!("Write V1246.0 error: {:?}. Reconnecting...", e);
                break;
            }

            if let Err(e) = plc
                .write_bit(S7_AREA_DB, LOGO_VM_DB, DIGITAL_BYTE_ADDR, 1, write_bit_1)
                .await
            {
                println!("Write V1246.1 error: {:?}. Reconnecting...", e);
                break;
            }

            if let Err(e) = plc
                .write_db(LOGO_VM_DB, ANALOG_WORD_ADDR, &write_analog.to_be_bytes())
                .await
            {
                println!("Write VW1118 error: {:?}. Reconnecting...", e);
                break;
            }

            // --- 2. READ VALUES BACK FROM LOGO! VM (DB1) ---
            // Read digital byte VB1246 (contains V1246.0 and V1246.1)
            if let Err(e) = plc
                .read_db(LOGO_VM_DB, DIGITAL_BYTE_ADDR, &mut digital_buf)
                .await
            {
                println!("Read VB1246 error: {:?}. Reconnecting...", e);
                break;
            }

            // Read analog word VW1118 (2 bytes, big-endian signed 16-bit integer)
            if let Err(e) = plc
                .read_db(LOGO_VM_DB, ANALOG_WORD_ADDR, &mut analog_buf)
                .await
            {
                println!("Read VW1118 error: {:?}. Reconnecting...", e);
                break;
            }

            let bit_1246_0 = (digital_buf[0] & (1 << 0)) != 0;
            let bit_1246_1 = (digital_buf[0] & (1 << 1)) != 0;
            let analog_1118 = i16::from_be_bytes(analog_buf);

            println!(
                "LOGO! VM -> V1246.0: {}, V1246.1: {}, VW1118: {}",
                bit_1246_0, bit_1246_1, analog_1118
            );

            Timer::after(Duration::from_secs(1)).await;
        }

        plc.disconnect();
        Timer::after(Duration::from_secs(2)).await;
    }
}

#[embassy_executor::task]
async fn wifi_connection(mut controller: WifiController<'static>) {
    println!("Starting Wi-Fi connection task...");
    loop {
        println!("Connecting to Wi-Fi SSID: {}...", SSID);
        match controller.connect_async().await {
            Ok(_) => {
                println!("Wi-Fi connected!");
                let info = controller.wait_for_disconnect_async().await;
                println!("Wi-Fi disconnected: {:?}. Reconnecting...", info);
            }
            Err(e) => {
                println!("Wi-Fi connect error: {:?}. Retrying in 5s...", e);
            }
        }
        Timer::after(Duration::from_secs(5)).await;
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface>) {
    runner.run().await
}
