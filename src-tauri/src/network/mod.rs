//! Network subsystem for Aether-Core.
//!
//! Handles interface discovery, mode management, packet capture,
//! and interaction with the Linux wireless stack.

pub mod attack_suite;
pub mod audit;
pub mod crack;
pub mod external_audit;
pub mod interface_scanner;
pub mod mode_controller;
pub mod packet_sniffer;
pub mod pwnagotchi;
pub mod types;

pub use interface_scanner::InterfaceScanner;
pub use mode_controller::ModeController;
pub use packet_sniffer::{CaptureHandle, RawFrameObservation};
pub use types::{
    BeaconBatch, BeaconFrame, CaptureStatus, CaptureStoppedEvent, CapturedPcapInfo,
    EnvironmentInfo, InterfaceMode, InterfaceModeResult, NetworkInterface, SpectrumBin,
    ToolAvailability,
};
