#![allow(non_upper_case_globals)]

use types_guc::config_enum_entry;

use crate::slots::{GucEnumOptionsSlot, GucSlot};

pub static archive_mode_options: GucEnumOptionsSlot = GucSlot::new("archive_mode_options");
pub static dynamic_shared_memory_options: GucEnumOptionsSlot = GucSlot::new("dynamic_shared_memory_options");
pub static io_method_options: GucEnumOptionsSlot = GucSlot::new("io_method_options");
pub static recovery_target_action_options: GucEnumOptionsSlot = GucSlot::new("recovery_target_action_options");
pub static wal_level_options: GucEnumOptionsSlot = GucSlot::new("wal_level_options");
pub static wal_sync_method_options: GucEnumOptionsSlot = GucSlot::new("wal_sync_method_options");

pub static hnsw_iterative_scan_options: &[config_enum_entry] = &[
    config_enum_entry { name: "off", val: 0, hidden: false },
    config_enum_entry { name: "relaxed_order", val: 1, hidden: false },
    config_enum_entry { name: "strict_order", val: 2, hidden: false },
];

pub static ivfflat_iterative_scan_options: &[config_enum_entry] = &[
    config_enum_entry { name: "off", val: 0, hidden: false },
    config_enum_entry { name: "relaxed_order", val: 1, hidden: false },
];
