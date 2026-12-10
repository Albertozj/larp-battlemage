//! Intel GPU generation classification by PCI device ID, with adapter-name
//! fallback for future SKUs or virtualized adapters.
//!
//! Parallel to [`crate::amdgen`]: lets Battlemage (`Xe2-HPG`) and Alchemist
//! (`Xe-HPG`) pick their own verified runtime defaults (`LARP_MESH_REST=sig`
//! + `LARP_MESH_RUN=1` on Battlemage vs `LARP_MESH_REST=bind` on Alchemist)
//! without affecting AMD or NVIDIA adapters.

/// An Intel GPU architecture generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntelGen {
    /// Arc A-series discrete GPUs (DG2 / Xe-HPG: A310, A380, A580, A750, A770, Pro A-series).
    Alchemist,
    /// Arc B-series discrete GPUs (BMG / Xe2-HPG: B570, B580, Pro B50/B60).
    Battlemage,
    /// Integrated Arc GPUs (Xe-LPG Meteor/Arrow Lake, Xe2-LPG Lunar/Panther Lake).
    Integrated,
}

impl IntelGen {
    /// Human-readable name for startup logs.
    pub(crate) fn name(self) -> &'static str {
        match self {
            IntelGen::Alchemist => "Alchemist (Xe-HPG)",
            IntelGen::Battlemage => "Battlemage (Xe2-HPG)",
            IntelGen::Integrated => "Integrated (Xe-LPG/Xe2-LPG)",
        }
    }
}

/// Classifies an Intel adapter (`VendorId == 0x8086`) by its PCI device ID.
pub(crate) fn generation(device_id: u32) -> Option<IntelGen> {
    match device_id {
        // DG2 / Xe-HPG: Arc A-series desktop, mobile, Pro A-series, Flex.
        0x5690..=0x56cf => Some(IntelGen::Alchemist),
        // BMG / Xe2-HPG: Arc B580 (0xE20B), B570 (0xE20C), Pro B60/B50, etc.
        0xe200..=0xe2ff => Some(IntelGen::Battlemage),
        // Xe-LPG (Meteor Lake / Arrow Lake) and Xe2-LPG (Lunar Lake / Panther Lake).
        0x7d40..=0x7dff | 0x6420 | 0x64a0..=0x64af | 0xb080..=0xb0bf => Some(IntelGen::Integrated),
        _ => None,
    }
}

/// Classifies an Intel adapter by PCI device ID first, falling back to
/// known Arc model tokens in `adapter_name` when the PCI ID is unrecognized.
pub(crate) fn detect(device_id: u32, adapter_name: &str) -> Option<IntelGen> {
    if let Some(intel_gen) = generation(device_id) {
        return Some(intel_gen);
    }
    let upper = adapter_name.to_ascii_uppercase();
    if ["B580", "B570", "B60", "B50"].iter().any(|tok| upper.contains(tok)) {
        return Some(IntelGen::Battlemage);
    }
    if ["A770", "A750", "A580", "A380", "A310"].iter().any(|tok| upper.contains(tok)) {
        return Some(IntelGen::Alchemist);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_by_device_id() {
        // Battlemage (BMG / Xe2-HPG)
        assert_eq!(generation(0xe20b), Some(IntelGen::Battlemage)); // Arc B580
        assert_eq!(generation(0xe20c), Some(IntelGen::Battlemage)); // Arc B570
        assert_eq!(generation(0xe211), Some(IntelGen::Battlemage)); // Arc Pro B60
        assert_eq!(generation(0xe212), Some(IntelGen::Battlemage)); // Arc Pro B50

        // Alchemist (DG2 / Xe-HPG)
        assert_eq!(generation(0x56a0), Some(IntelGen::Alchemist)); // Arc A770
        assert_eq!(generation(0x56a1), Some(IntelGen::Alchemist)); // Arc A750
        assert_eq!(generation(0x56a2), Some(IntelGen::Alchemist)); // Arc A580
        assert_eq!(generation(0x56a5), Some(IntelGen::Alchemist)); // Arc A380
        assert_eq!(generation(0x56a6), Some(IntelGen::Alchemist)); // Arc A310
        assert_eq!(generation(0x5690), Some(IntelGen::Alchemist)); // Arc A770M
        assert_eq!(generation(0x56b0), Some(IntelGen::Alchemist)); // Arc Pro A-series
        assert_eq!(generation(0x56c0), Some(IntelGen::Alchemist)); // Data Center GPU Flex

        // Integrated (Xe-LPG / Xe2-LPG)
        assert_eq!(generation(0x7d55), Some(IntelGen::Integrated)); // Meteor Lake
        assert_eq!(generation(0x6420), Some(IntelGen::Integrated)); // Lunar Lake
        assert_eq!(generation(0x64a0), Some(IntelGen::Integrated)); // Lunar Lake
        assert_eq!(generation(0xb080), Some(IntelGen::Integrated)); // Panther Lake

        // Unknown IDs
        assert_eq!(generation(0x0000), None);
        assert_eq!(generation(0x9999), None);
    }

    #[test]
    fn detect_falls_back_to_adapter_name() {
        // PCI ID takes precedence over adapter name
        assert_eq!(detect(0xe20b, "Unknown GPU"), Some(IntelGen::Battlemage));
        assert_eq!(detect(0x56a1, "Unknown GPU"), Some(IntelGen::Alchemist));

        // Unknown PCI ID falls back to adapter name tokens
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) B580 Graphics"), Some(IntelGen::Battlemage));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) B570 Graphics"), Some(IntelGen::Battlemage));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) Pro B60 Graphics"), Some(IntelGen::Battlemage));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) Pro B50 Graphics"), Some(IntelGen::Battlemage));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) A770 Graphics"), Some(IntelGen::Alchemist));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) A750 Graphics"), Some(IntelGen::Alchemist));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) A580 Graphics"), Some(IntelGen::Alchemist));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) A380 Graphics"), Some(IntelGen::Alchemist));
        assert_eq!(detect(0x0000, "Intel(R) Arc(TM) A310 Graphics"), Some(IntelGen::Alchemist));
        assert_eq!(detect(0x0000, "Intel(R) UHD Graphics 770"), None);
    }
}
