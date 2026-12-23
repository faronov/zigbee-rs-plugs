# Hardware, protocol, and implementation evidence

Implementation in this repository is original. Public sources are used for
hardware connections, product identifiers, protocol constants, and safety
boundaries.

## Implementation

- Shared plug application:
  [`apps/plug-router`](../apps/plug-router/).
- TLSR8258 composition:
  [`firmware/tlsr8258-plug`](../firmware/tlsr8258-plug/).
- EFR32 BRD4181A board contract:
  [`boards/efr32mg21-brd4181a-plug`](../boards/efr32mg21-brd4181a-plug/).
- EFR32 proof product/layout:
  [`products/plug-efr32-proof`](../products/plug-efr32-proof/).
- Core router frontend:
  [`apps/router@d53beb5`](https://github.com/faronov/zigbee-rs/tree/d53beb52b19ced351c056550085fbddbde1485ea/apps/router).
- Core runtime, EFR32/TLSR8258 HALs, and MAC backends:
  [`faronov/zigbee-rs@d53beb5`](https://github.com/faronov/zigbee-rs/tree/d53beb52b19ced351c056550085fbddbde1485ea).

The manifests pin this exact core revision as a Git dependency.

## External hardware and protocol sources

- Legacy BL0937 pin map:
  [`devbis/zigbee-rs@2d8214c`](https://github.com/devbis/zigbee-rs/commit/2d8214cfbb4abef329f3f01cd1e1631733dd61c7).
- BL0942 TS011F connections and known fingerprints:
  [`slacky1965/tuya_plug_ts011f_zrd@d2e0eaa`](https://github.com/slacky1965/tuya_plug_ts011f_zrd/tree/d2e0eaa47539dd75229b12cde347ba9150c348a9).
- Experimental 512 KiB `_TZ3000_gjnozsaz` stock identity:
  [`slacky1965/tuya_plug_ts011f_zrd@5f8f1ea`](https://github.com/slacky1965/tuya_plug_ts011f_zrd/tree/5f8f1ea3332ec069343ab3323675b98e5c80c7c1).
- Independent TS011F/BL0942 implementation (pins, UART, protection defaults;
  its reference coefficients agree with `common_reference_board` within 2%):
  [`pvvx/TlsrSmartSwitch@2d130ef`](https://github.com/pvvx/TlsrSmartSwitch/tree/2d130ef9ef685442215a929fd506dbb50a9f1ecf).
- TLSR8656 (512 KiB `_TZ3000_gjnozsaz`): 64 KiB SRAM, 512 KiB flash,
  [Telink datasheet](https://www.mouser.com/datasheet/2/1039/DS_TLSR8656_E_Datasheet_for_Telink_Zigbee_RF4CE_So-2301433.pdf).
- BRD4181A part number and pins:
  [Silicon Labs UG386](https://www.silabs.com/documents/public/user-guides/ug386-brd4181a-user-guide.pdf).
- BL0942 register protocol:
  [Belling BL0942 V1.06 datasheet](https://www.belling.com.cn/media/file_object/bel_product/BL0942/datasheet/BL0942_V1.06_en.pdf).
- ZiGate Trust Center authentication fix:
  [`fairecasoimeme/ZiGate v3.1d...v3.1e`](https://github.com/fairecasoimeme/ZiGate/compare/v3.1d...v3.1e).
- Zbeacon TS011F BL0937 pin map, calibration, and 512 KiB geometry: a
  user-owned full stock dump, SHA-256
  `ede1ab20ae7c05f26de25dcf84e0ed964f3b9da918b431de3ca767c9c243c7cd`.
  It contains live Zigbee identity/security state and is deliberately not
  included in this repository.

No stock OTA fingerprint is permission to flash. Physical PCB inspection, a
preserved dump, live JEDEC verification, and a matching product target remain
mandatory.
