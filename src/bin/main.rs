// ============================================================================================================
// Bare-metal (`no_std`) ESP32 Siemens S7 PLC client (`esp-hal` + `esp-rtos` + Embassy).
//
// Real-time & performance notes:
// - Fast & lightweight: Microsecond async wake-ups, zero-copy `embassy-net`, static memory.
// - Soft real-time (~10–100 ms): Ideal for S7 over Wi-Fi; wireless jitter prevents <1 ms hard RT.
// - Cooperative tasks: Always `.await` in loops and minimize `println!` to avoid blocking `net_task`.
// ============================================================================================================


// ============================================================================================================
// Bare-metal ESP32 firmware entry point using `esp-hal`, `esp-rtos`, and Embassy.
// ============================================================================================================


// ============================================================================================================
// Opts out of the standard library (`std`), restricting code to `core` (and `alloc` where enabled).
// Required on microcontrollers where OS features like threads, filesystems, and sockets don't exist.
// ============================================================================================================
#![no_std]


// ============================================================================================================
// Tells the compiler not to generate the standard `crt0`/`main` OS startup wrapper.
// Instead, the low-level chip runtime (`_start`) jumps directly to our `#[esp_rtos::main]` symbol.
// ============================================================================================================
#![no_main]


// ============================================================================================================
// Explicitly links Rust's core `alloc` library (required in `#![no_std]` environments).
//
// * **Why needed:** Unlike `std` projects where `alloc` is included automatically, bare-metal
//   firmware only includes `core` by default.
// * **How it works:** Bridges dynamic memory types (like `Vec`, `String`, and `Box`) to the
//   global heap allocator registered via `esp_alloc` so `esp-radio` and your app can allocate memory.
// ============================================================================================================
extern crate alloc;


// ============================================================================================================
// Imports [`Spawner`] from `embassy-executor` to schedule async tasks on the `esp-rtos` runtime.
//
// * **Where it comes from:** Passed automatically into `async fn main(spawner: Spawner)` by `#[esp_rtos::main]`.
// * **What it does:** Calling `spawner.spawn(task_fn(...))` registers additional `#[embassy_executor::task]`
//   functions to run concurrently alongside `main` (e.g., driving Wi-Fi and the TCP/IP stack).
// ============================================================================================================
use embassy_executor::Spawner;


// ============================================================================================================
// Imports bare-metal (`no_std`), zero-heap TCP/IP networking primitives from `embassy-net`:
//
// * [`TcpSocket`]: Async TCP client socket passed to `S7Client` to exchange packets with the PLC (port 102).
// * [`NetConfig`]: IP configuration for the network stack (e.g., DHCP or static IPv4 address).
// * [`Ipv4Address`]: Represents 32-bit IPv4 addresses (such as the PLC's target IP or static gateway).
// * [`Runner`]: Background worker that continuously polls the Wi-Fi `Interface` and drives packet I/O.
// * [`StackResources`]: Statically allocated socket and ARP/DNS table storage (wrapped in `StaticCell`).
// ============================================================================================================
use embassy_net::{
    tcp::TcpSocket, 
    Config as NetConfig, 
    Ipv4Address, 
    Runner, 
    StackResources
};


// ============================================================================================================
// Imports async time primitives from `embassy-time` (backed by the hardware `TimerGroup` driver):
//
// * [`Duration`]: Represents a span of time (e.g., `Duration::from_secs(1)` or `Duration::from_millis(500)`).
// * [`Timer`]: Non-blocking async delay (`Timer::after(...).await`). Unlike a busy-wait `delay_ms()`,
//   `.await` yields control back to the `esp-rtos` executor so background tasks (like Wi-Fi and
//   TCP/IP) keep running while this task waits.
// ============================================================================================================
use embassy_time::{Duration, Timer};


// ============================================================================================================
// Links `esp-alloc` anonymously (`as _`) to register the global heap allocator (`#[global_allocator]`).
//
// * **Why `as _`:** Ensures the compiler links the crate's global allocator symbol even when
//   no types from `esp_alloc` are referenced directly in this file.
// * **Why needed:** Bare-metal `#![no_std]` firmware has no default heap. Crates like `esp-radio`
//   (Wi-Fi driver) or `alloc` types (`Vec`, `String`, `Box`) rely on this allocator once
//   a heap memory region is initialized via `esp_alloc::heap_allocator!(...)` inside `main()`.
// ============================================================================================================
use esp_alloc as _;


// ============================================================================================================
// Links `esp-backtrace` anonymously (`as _`) to satisfy `#![no_std]`'s `#[panic_handler]` requirement.
//
// * **Why `as _`:** You never call functions from this crate directly; importing it ensures
//   the compiler links its global `#[panic_handler]` symbol into the final binary.
// * **What it does on crash:** If `.unwrap()` fails or an out-of-bounds panic occurs, it
//   prints the panic location, CPU registers, and call stack addresses over serial
//   (decoded automatically when using `espflash monitor`).
// ============================================================================================================
use esp_backtrace as _;


// ============================================================================================================
// Imports essential bare-metal peripheral drivers from `esp-hal`:
//
// * [`CpuClock`]: Configures the system CPU clock speed (typically `CpuClock::max()` for Wi-Fi/RTOS).
// * [`Rng`]: Hardware True Random Number Generator used to seed `embassy-net` TCP sequence
//   numbers, DHCP transaction IDs, and Wi-Fi cryptography.
// * [`TimerGroup`]: Hardware timer peripheral (`TIMG0`/`TIMG1`) passed to `esp_rtos::start()`
//   to provide the underlying timebase for Embassy async timers and task preemption.
// ============================================================================================================
use esp_hal::{
    clock::CpuClock,
    rng::Rng,
    timer::timg::TimerGroup,
};


// ============================================================================================================
// Imports the bare-metal [`println!`] macro from `esp-println`.
//
// * **Why needed:** Standard Rust `std::println!` does not exist in `#![no_std]` firmware.
// * **How it works:** Writes formatted text directly to the chip's serial output (UART0 or
//   USB-Serial/JTAG, depending on Cargo features) so you can view logs via `espflash monitor`.
// * **Note:** Blocking I/O—frequent calls inside tight async loops can briefly delay tasks.
// ============================================================================================================
use esp_println::println;


// ============================================================================================================
// Imports `esp-radio` Wi-Fi primitives for connecting the ESP32 as a wireless client (Station):
//
// * [`StationConfig`]: Holds SSID, password, and connection settings for joining a Wi-Fi access point.
// * [`AuthenticationMethodConfig`]: Specifies the AP security protocol (e.g., WPA2-Personal, Open).
// * [`WifiConfig`]: Top-level Wi-Fi mode configuration passed to the controller.
// * [`Interface`]: Raw Ethernet-frame network interface bridged into `embassy-net` for TCP/IP traffic.
// * [`WifiController`]: Manages Wi-Fi hardware lifecycle (starting radio, scanning, connecting/reconnecting).
// ============================================================================================================
use esp_radio::wifi::{
    sta::StationConfig, AuthenticationMethodConfig, Config as WifiConfig, Interface,
    WifiController,
};


// ============================================================================================================
// Imports Siemens S7 protocol primitives from the local `rust7_no_std` crate (`src/lib.rs`).
//
// * [`S7Client`]: Bare-metal (`no_std`) client used to connect to and read/write memory on a Siemens PLC.
// * [`S7_AREA_DB`]: Memory area identifier targeting PLC Data Blocks (DB) during read/write requests.
// ============================================================================================================
use rust7_no_std::client::{S7Client, S7_AREA_DB};


// ============================================================================================================
// Imports [`StaticCell`], a helper for safely allocating `'static` memory in `no_std` firmware.
//
// Why this is needed in bare-metal async Rust:
// * **No heap required:** Reserves memory in static RAM (`.bss`) at compile time, avoiding `alloc`.
// * **Safe one-time init:** Lets you initialize hardware structs (like Wi-Fi controllers or DMA buffers)
//   at runtime inside `main()` and get back a `&'static mut T` reference.
// * **Task sharing:** Embassy tasks (`#[embassy_executor::task]`) cannot borrow local stack variables
//   from `main()`, so `StaticCell` promotes them to `'static` lifetimes safely.
// ============================================================================================================
use static_cell::StaticCell;


// ===============================================================
// Pass credentials at compile time:
// SSID="your_ssid" PASSWORD="your_password" cargo run --release
// ===============================================================
const SSID: &str = match option_env!("SSID") {
    Some(val) => val,
    None => "YOUR_WIFI_SSID",
};
const PASSWORD: &str = match option_env!("PASSWORD") {
    Some(val) => val,
    None => "YOUR_WIFI_PASSWORD",
};


// ==============================================================
// Siemens LOGO! IP and S7 Port
// ==============================================================
const PLC_IP: Ipv4Address = Ipv4Address::new(192, 168, 0, 2);
const S7_PORT: u16 = 102;


// ======================================================================================================
// Siemens LOGO! VM Addresses
// Note: In Siemens LOGO!, V1246.0..1 and VW1118 are Network Inputs and Analog Input Marker (NI / AM1)
// ======================================================================================================
const LOGO_VM_DB: u16 = 1;
const DIGITAL_BYTE_ADDR: u16 = 1246; // V1246.0 and V1246.1
const ANALOG_WORD_ADDR: u16 = 1118;  // VW1118 (2 bytes: VB1118..VB1119)


// =============================================================================================
// Generates the `ESP_APP_DESC` metadata header expected by the ESP-IDF 2nd-stage bootloader.
//
// Places a C-compatible `EspAppDesc` struct (containing the magic word `0xABCD5432`,
// project name, firmware version, build date/time, and MMU page size) at the start of the
// application binary. Without this, the bootloader or `espflash` will reject the image.
// =============================================================================================
esp_bootloader_esp_idf::esp_app_desc!();


// ==========================================================================================
// Firmware application entry point (invoked after the bootloader and `_start` setup).
//
// Under the hood, this attribute macro:
// 1. Exposes the `main` symbol to the bare-metal runtime (`riscv-rt` / `xtensa-lx-rt`).
// 2. Creates the `esp-rtos` Embassy async task executor.
// 3. Spawns this `async fn main` as the initial background task with a [`Spawner`] handle.
// ==========================================================================================
#[esp_rtos::main]


// ==========================================================================================
// Root firmware task that runs asynchronously on the executor.
//
// * `async`: Allows non-blocking `.await` calls (yields CPU while waiting for timers/peripherals).
// * `spawner`: Handle used to spawn additional background `#[embassy_executor::task]` functions.
// ==========================================================================================
async fn main(spawner: Spawner) {


    // ==========================================================================================
    // Build the HAL startup configuration, boosting the CPU to its highest supported clock speed
    // (e.g., 160 MHz / 240 MHz depending on the ESP32 variant) to meet `esp-radio` Wi-Fi timing needs.
    // ==========================================================================================
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());


    // ==========================================================================================
    // Initialize low-level chip clocks/watchdogs and return the `Peripherals` singleton struct.
    // Every hardware peripheral (timers, Wi-Fi radio, GPIO, RNG) is moved out of `peripherals`
    // so Rust's ownership system prevents two drivers from accidentally sharing the same hardware.
    // ==========================================================================================
    let peripherals = esp_hal::init(config);


    // =======================================================
    // 1. Initialize Heap (required by esp-radio Wi-Fi)
    // =======================================================
    esp_alloc::heap_allocator!(size: 72 * 1024);


    // =======================================================
    // 2. Start Embassy RTOS scheduler
    // =======================================================
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);


    // =======================================================
    // 3. Configure Wi-Fi Station
    // =======================================================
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


    // =======================================================
    // 4. Configure Embassy Network Stack with DHCP
    // =======================================================
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | (rng.random() as u64);

    static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
    let (stack, runner) = embassy_net::new(
        wifi_interface,
        NetConfig::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );


    // =======================================================
    // 5. Spawn background Wi-Fi and Network tasks
    // =======================================================
    spawner.spawn(wifi_connection(controller).expect("Failed to spawn wifi task"));
    spawner.spawn(net_task(runner).expect("Failed to spawn net task"));

    println!("Waiting for Wi-Fi link and DHCP IP...");
    stack.wait_config_up().await;
    if let Some(cfg) = stack.config_v4() {
        println!("Got IP address: {}", cfg.address);
    }


    // =======================================================
    // 6. Connect to Siemens LOGO! and run Read/Write loop
    // =======================================================
    let mut rx_buffer = [0u8; 1024];
    let mut tx_buffer = [0u8; 1024];


    // ==================================================================================================
    // Infinite application loop (there is no OS to return to if `main` finishes).
    //
    // Note on cooperative multitasking:
    // Every iteration should hit an `.await` (such as `Timer::after(...).await` or a channel/event).
    // Without an `.await`, this loop will starve other spawned tasks and prevent CPU sleep.
    // ==================================================================================================
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx_buffer, &mut tx_buffer);
        socket.set_timeout(Some(Duration::from_secs(3)));


        // ===========================================================
        // Keep TCP socket alive in the background while main sleeps
        // ===========================================================
        socket.set_keep_alive(Some(Duration::from_millis(2500)));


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


            // ==================================================================================================
            // For simulation and safe use for 4 mechanical (potential-free/isolated) relay outputs
            // Greater delays will propery not work. in WiFi mode there LOGO will timeout the connection.
            // ==================================================================================================
            Timer::after(Duration::from_millis(3500)).await;
        }

        plc.disconnect();
        Timer::after(Duration::from_secs(2)).await;
    }
}


// ============================================================================================================
// Transforms an `async fn` into an Embassy background task with static state storage.
//
// * **Zero heap overhead:** Reserves a fixed static task control block in `.bss` at compile time
//   (by default, `pool_size = 1`, meaning only one instance of this task can be spawned at once).
// * **Strict `'static` rule:** All arguments passed into this task must have a `'static` lifetime
//   (such as values promoted via `StaticCell`), since the task outlives the function that spawned it.
// ============================================================================================================
#[embassy_executor::task]


// ============================================================================================================
// Background task responsible for managing the Wi-Fi radio lifecycle and access point connection.
//
// * `mut controller`: Takes exclusive ownership of the [`WifiController`] so this task can start
//   the radio, apply [`StationConfig`], and poll for disconnects to trigger automatic reconnection.
// * `'static`: Required by Embassy tasks since this loop runs indefinitely alongside `main`.
// ============================================================================================================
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


// ============================================================================================================
// Statically allocates a background Embassy task for the network stack runner.
//
// Running `runner.run().await` in its own task ensures incoming/outgoing TCP/IP packets
// are processed immediately in the background while `main` handles S7 PLC communication.
// ============================================================================================================
#[embassy_executor::task]


// ============================================================================================================
// Background worker that powers the `embassy-net` TCP/IP stack.
//
// * `mut runner`: Owns the [`Runner`] bound to the `esp-radio` Wi-Fi [`Interface`].
// * `runner.run().await`: Enters an internal infinite async loop that processes incoming/outgoing
//   packets, handles DHCP leases and ARP resolution, and wakes up `TcpSocket` tasks when data arrives.
// ============================================================================================================
async fn net_task(mut runner: Runner<'static, Interface>) {
    runner.run().await
}
