//! Exercises the parts of the SDK the example mods do not: messages between
//! mods, interactive blocks and devices.

use rve_mod::prelude::*;

#[derive(Default)]
struct Probe {
    button: BlockId,
}

impl Mod for Probe {
    fn start(&mut self, host: &mut Host, _reason: StartReason) {
        let def = BlockDef::new("probe:button", [200, 40, 40]).interactive();
        self.button = host.register_block(def).expect("register button");
        assert!(host.block_info(self.button).is_some_and(|def| def.interactive));
        host.watch(self.button);
        host.register_device(self.button, "button", "A test device.", &[("ping", "Returns its arguments.")])
            .expect("register device");

        host.listen("probe:echo");
        host.publish_value("echo", &42u32);
    }

    fn message(&mut self, host: &mut Host, message: Message) {
        let value = message.value::<u32>().expect("a number");
        host.log(format!("heard {value} on {} from {}", message.topic, message.from));
    }

    fn block_used(&mut self, host: &mut Host, used: BlockUse) {
        host.log(format!("pressed by player {}", used.player));
    }

    fn device_call(&mut self, _host: &mut Host, request: DeviceRequest) -> Result<Datum, String> {
        match request.method.as_str() {
            "ping" => Ok(Datum::List(request.args)),
            other => Err(format!("a button cannot {other}")),
        }
    }
}

rve_mod::export! {
    mod: Probe,
    id: "probe",
    version: "9.9.9",
    permissions: "blocks messages devices",
}
