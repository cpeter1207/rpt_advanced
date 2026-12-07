//! Run the actual CLI against the real TLS coordinator and serialized synthetic radio.
use super::*;
use crate::abi;
use std::ffi::c_void;

pub(super) unsafe extern "C" fn control(
    context: *mut c_void,
    _: *mut c_void,
    req: *mut abi::rptadv_radio_control_v1,
    _: abi::rptadv_text_sink_v1,
    _: *mut c_void,
) -> i32 {
    // SAFETY: the fixture table and exclusive scalar request outlive this callback.
    let (state, req) = unsafe { (&*context.cast::<Counters>(), &mut *req) };
    if req.operation == 7 {
        req.command.value = 0;
        req.command.flags = 0;
        return 0;
    }
    let event = match req.operation {
        2 => {
            let before = req.command.value;
            match req.command.command {
                abi::URP_AST_COMMAND_GET_MIXER => {
                    let initial = match req.command.target {
                        abi::URP_AST_MIXER_RECEIVE => 317,
                        abi::URP_AST_MIXER_TRANSMIT_A => 442,
                        abi::URP_AST_MIXER_TRANSMIT_B => 999,
                        _ => return -7,
                    };
                    req.command.value = state
                        .maintenance_mixers
                        .lock()
                        .unwrap()
                        .get(&req.command.target)
                        .copied()
                        .unwrap_or(initial);
                }
                abi::URP_AST_COMMAND_SET_MIXER => {
                    state
                        .maintenance_mixers
                        .lock()
                        .unwrap()
                        .insert(req.command.target, before);
                }
                abi::URP_AST_COMMAND_READ_EEPROM => {
                    if let Some(words) = *state.maintenance_eeprom.lock().unwrap() {
                        req.command.eeprom_words = words;
                    } else {
                        req.command.eeprom_words[63] = 925;
                    }
                }
                abi::URP_AST_COMMAND_WRITE_EEPROM => {
                    *state.maintenance_eeprom.lock().unwrap() = Some(req.command.eeprom_words);
                }
                abi::URP_AST_COMMAND_SAVE_TUNING_EEPROM => (),
                abi::URP_AST_COMMAND_SET_TEST_TONE
                | abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT
                | abi::URP_AST_COMMAND_SET_SUBAUDIBLE_OVERRIDE => (),
                _ => return -7,
            };
            (req.command.command, before)
        }
        3 => (100, i64::from(req.keyed)),
        4 if state
            .blocked_manual_clear
            .get()
            .is_some_and(|path| path.exists()) =>
        {
            return -7;
        }
        4 if state.blocked_manual_clear.get().is_some_and(|path| {
            let retiring = path.with_extension("retiring");
            let refused = path.with_extension("refused");
            // Acknowledge the physical refusal and keep refusing until the client releases it.
            refused.exists() || (retiring.exists() && std::fs::rename(retiring, refused).is_ok())
        }) =>
        {
            let mut events = state.maintenance.lock().unwrap();
            if events.last() != Some(&(103, 0)) {
                events.push((103, 0)); // Coalesce retries while the retiring radio refuses clear.
            }
            return -7;
        }
        4 => (101, 0),
        _ => return -7,
    };
    state.maintenance.lock().unwrap().push(event);
    0
}
pub(super) fn exercise(client: &Client<'_>, resource: &str, counters: &Counters) {
    let cli = std::env::var_os("RPTADV_TEST_OPERATOR_CLI").expect("compiled operator CLI required");
    let result = Command::new("python3")
        .args(["-c", include_str!("maintenance_session.py")])
        .arg(cli)
        .arg(client.pki)
        .arg(client.port.to_string())
        .arg(resource)
        .arg(
            counters
                .blocked_manual_clear
                .get_or_init(|| client.pki.join("blocked-manual-clear")),
        )
        .status()
        .unwrap();
    assert!(
        result.success(),
        "actual operator CLI and connected lease requests"
    );
    wait_until(|| {
        counters
            .maintenance
            .lock()
            .unwrap()
            .ends_with(&[(103, 0), (101, 0), (102, 0)])
    });
    assert_eq!(
        *counters.maintenance.lock().unwrap(),
        [
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_READ_EEPROM, 0),
            (abi::URP_AST_COMMAND_SET_TEST_TONE, 1),
            (abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 1),
            (abi::URP_AST_COMMAND_SET_SUBAUDIBLE_OVERRIDE, 1),
            (100, 1),
            (100, 0),
            (abi::URP_AST_COMMAND_SET_MIXER, 614),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_WRITE_EEPROM, 0),
            (abi::URP_AST_COMMAND_SAVE_TUNING_EEPROM, 0),
            (abi::URP_AST_COMMAND_READ_EEPROM, 0),
            (101, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 1),
            (101, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (100, 1),
            (101, 0),
            (100, 1),
            (101, 0),
            (100, 1),
            (101, 0),
            (100, 1),
            (103, 0),
            (101, 0),
            (102, 0),
        ],
        "actual scalar callback sequence, exactly once per admitted operation and clear"
    );
}
