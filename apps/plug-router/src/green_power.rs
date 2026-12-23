//! Green Power Proxy Basic endpoint declaration.

use zigbee_mac::MacDriver;
use zigbee_runtime::builder::DeviceBuilder;
use zigbee_zcl::{ClusterId, DeviceId};

const GP_ENDPOINT: u8 = 242;
const GP_PROFILE_ID: u16 = 0xA1E0;
const GP_PROXY_BASIC: DeviceId = DeviceId(0x0061);
const GREEN_POWER: ClusterId = ClusterId(0x0021);

/// Declare the GP Proxy Basic on endpoint 242 (Green Power cluster client).
///
/// The core runtime answers Green Power frames on this endpoint by itself,
/// but at the pinned revision it does not list the endpoint in Active_EP_rsp
/// or answer Simple_Desc_req for it.
pub fn declare_green_power_endpoint<M: MacDriver>(builder: DeviceBuilder<M>) -> DeviceBuilder<M> {
    builder.endpoint(GP_ENDPOINT, GP_PROFILE_ID, GP_PROXY_BASIC, |endpoint| {
        endpoint.cluster_client(GREEN_POWER)
    })
}
