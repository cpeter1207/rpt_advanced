# Radio operation and limits

These instructions cover the Standalone controller, version
`0.1.0~alpha39-1`, on Debian 13 for 64-bit Raspberry Pi and AMD64 systems.
This is an alpha release. Check the station on the intended equipment
before putting it on the air.

## Know what to listen for

Each radio port has its own receive and transmit settings. The controller
uses 48 kHz local audio. The USBRadioPlus runtime handles radio interfaces,
including CM119 signaling. Check the selected audio device, wiring profile,
carrier detection and push-to-talk (PTT) signal for each port.

| Port setting | What to expect |
| --- | --- |
| `duplex_mode` set to `half` | The radio takes turns receiving and transmitting. Use a recording or a cooperating peer to check the return audio after you unkey. |
| `duplex_mode` set to `full` | With local repeat configured, listen for the receiver audio on the transmitter while the input is active. Check for gaps and clipping at both ends of a transmission. |

Start with network links disconnected. Confirm the selected port sees
carrier and any required tone or digital code. Speak at normal volume,
release PTT and wait for the response. Check another port separately if
the station has more than one. The [configuration guide](configuration.md)
covers port settings and how to apply them.

## Play back a local recording

Use parrot mode to check the sound of the received signal. It records up
to the first 30 seconds of a burst at 48 kHz. For an isolated test, set the
following fields in the radio's general settings. This fragment shows
only the fields being changed.

```json
{
  "parrot": {
    "enabled": true,
    "unlinked_only": true
  }
}
```

1. Confirm there are no connected links or calls. With `unlinked_only`
   selected, the controller captures local receiver audio only while
   disconnected.
2. Make a short transmission with a clear start and finish. Release PTT
   and keep the receiver quiet. New activity cancels a waiting or playing
   response.
3. Listen for the peak and root-mean-square (RMS) readings in whole dBFS,
   followed by the recording. Peak measures the strongest sample. RMS
   describes the overall level. Repeated peaks at 0 dBFS warrant a check
   for clipping. If speech is unavailable, listen for the recording alone.
4. Turn `parrot.enabled` off and apply the change. Make one more short
   transmission to confirm playback has stopped before restoring links.

With the factory map and administrator access, `*804` enables parrot and
`*805` disables it for the current session. Check the saved setting before
reloading. Without the unlinked restriction, playback can reach linked
peers. Never connect two stations that could replay one another's audio.

## Check squelch, speech detection and PTT

The receive path can require both carrier and signaling. Optional voice
activity detection (VAD) adds a speech check. In `kerchunk` mode the
first detected speech admits the burst. In `continuous` mode the detector
follows speech with a configured hang interval. If the beginning or end
of words is missing, compare receiver indication, VAD, squelch delay and
audio level before changing transmit gain.

A separate short-burst rule uses `kerchunk_max_ms` in receive timing.
The normal threshold is 500 ms. A brief key-up can finish without hang
time, courtesy tone or an every-release announcement. It also leaves spoken
messages in voice. A longer transmission switches them to Morse. A value of
zero disables this short-burst rule. Test with a longer spoken transmission
before diagnosing a missing tone.

After a normal transmission, listen through the configured hang time
and courtesy delay. Rekeying during the delay can cancel that tone.
Another active input, a due ID or a message can keep PTT keyed. A release
tail can play after hang time or key the transmitter again after a delay.
Check that PTT releases after the final audio and that the configured
transmit time-out operates on the actual radio.

## IDs, courtesy tones and announcements

Check the station callsign, ID interval, initial ID and quiet-time policy.
When several initial IDs qualify, one plays per qualifying key-up and the
controller takes turns through the eligible choices. Listen through a
normal ID interval as well as the first key-up. A manually triggered ID
only tells you how that selection sounds.

A message can combine named content, sound files, speech, tones and Morse.
Standalone includes the Sherpa speech helper and the Amy low voice in its
speech adapter package. File playback uses FFmpeg. Check both the selected
voice and the configured Morse alternative. Incoming traffic can cause a
spoken announcement to switch to Morse.

Assign a distinct `dtmf_id` to an ID, message, tail or event you want to
select by radio. For example, with `dtmf_id` set to `301`, send `*77301#`
and unkey. Check the playback destination before doing this on a linked
station. The factory command `*78` stops the current message and leaves
later schedules and other waiting messages intact.

Scheduled messages can run once at a local date and time, daily, on
selected weekdays, or at stepped minute or hour intervals. Check the
station clock and time zone. A scheduled message waits for quiet inputs
up to its configured start deadline. Its policy can then skip playback or
select Morse. Scheduled messages do not play over one another.

## Links, phones and site controls

- [AllStarLink operation](allstarlink-status.md) covers monitor and
  transceive calls, permanent links, status, keypad tests and remote
  commands. Check both directions of each link before relying on it.
- [EchoLink operation](echolink.md) covers validated accounts, direct
  and Proxy connections, numeric dialing and incoming chat. Avoid paths
  that return audio to its source.
- A configured phone patch has separate access rules. Verify who can
  place and answer calls and which audio can reach the transmitter.
  With the factory map, `*87` requests the voice menu and `*88` exits it.
  Check the station's actual command assignments before use.
- Site meters can report voltage, current or temperature. A station can
  use inputs, outputs, alarms, transmit inhibits and fan controls. With a
  configured meter or input selector, send `*76<selector>#` and unkey.
  A reading goes back to the requester. Check its age and quality before
  acting on it. Confirm an output change at the equipment or through
  independent readback.

## Troubleshoot by symptom

| Observation | Check first |
| --- | --- |
| No return audio on a half-duplex port | Release PTT, wait for quiet and check the parrot or peer connection. |
| Carrier appears but speech is missing | Confirm the receive source, tone requirements, VAD and mute settings for that port. |
| No courtesy tone after a brief key-up | Try a longer transmission and wait through the courtesy delay. |
| Audio starts late or clips | Compare the beginning and end of a local recording with a peer's report. Check the receive and transmit levels separately. |
| The transmitter stays keyed | Check other receivers, linked talkers, announcements, ID, hang time and release tails. |
| Management is unavailable | Check the separate station and API services. Verify local radio behavior independently. |

Use the installed operator credentials for the status command. The service
and journal checks help distinguish a station fault from a management
connection failure.

```sh
rpt-advanced-cli status
systemctl status rpt-advanced rpt-advanced-api
journalctl -b -u rpt-advanced -u rpt-advanced-api -n 100
```

Record the port, time, traffic source and whether the fault affected
receive, transmit, PTT or management. Software readings alone cannot
establish RF deviation, correct wiring or reliable peer interoperability.
Repeat these checks after a radio, package or configuration change.

[Installation](install.md) · [Operator manual](index.md)
