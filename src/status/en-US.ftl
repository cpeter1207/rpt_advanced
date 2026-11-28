status-no-value = Unavailable
status-configuration-state =
    { $state ->
        [pending] Pending
        [confirmed] Confirmed
        [failed] Failed
        [recovery_required] Recovery required
        [ready] Ready
        [interrupted] Interrupted
        [external_edit] External edit
        [storage_fault] Storage fault
        [secrets_unavailable] Secrets unavailable
       *[other] { $state }
    }
status-last-observed-value = { $value } (last observed)
status-yes = Yes
status-no = No
status-percent = { $value }%
status-feed-unavailable = Controller status is unavailable.
status-feed-loading = Loading controller status.
status-feed-snapshot = Point-in-time status snapshot.
status-feed-live = Live status connected.
status-feed-stale = Status feed interrupted. Showing the last available observations.
status-feed-unauthorized = Sign in to see controller status.
status-feed-removed = This port has been removed.
status-feed-paused = Automatic status updates paused. Showing the last captured status.
status-pause = Pause status updates
status-resume = Resume status updates
status-refresh = Refresh status
status-event-telemetry-failed = Public telemetry failed.
status-event-receiver-fault = Radio receiver observation failed.
status-no-stages = Audio meter stages are unavailable.
status-meters = Audio level meters
status-stage = Meter stage
status-freeze-meters = Freeze meters
status-read-levels = Read current levels
status-silence = Silence
status-level-entry = { $name } { $value }.
status-readout = Reading { $number } for { $stage }. { $values }
status-alignment = Playback timing
status-alignment-aligned = Aligned at browser track delivery.
status-alignment-pending = Waiting for a matching browser track observation.
status-alignment-unaligned = Playback alignment unavailable.
status-alignment-stale = Browser track observation is stale.
status-stage-name = { $chain } · { $stage }
status-stage-channel-name = { $chain } · { $stage } · { $signal }
status-chain-local-rx = Local receive
status-chain-local-tx = Local transmit
status-stage-device-input = Device input
status-stage-radio-receive-dsp = Radio receive processing
status-stage-detector-input = Speech and signaling detector input
status-stage-provider-output = Audio provider output
status-stage-local-gate = Local receive gate
status-stage-local-ring-output = Local delay output
status-stage-station-input = Station receive mix input
status-stage-voice = Voice
status-stage-telemetry-input = Telemetry before level adjustment
status-stage-telemetry = Telemetry
status-stage-incoming-text = Incoming text
status-stage-regeneration = Regenerated signaling
status-stage-programme = Combined outgoing audio
status-stage-radio-transmit-dsp = Radio transmit processing
status-stage-signaling = Signaling
status-stage-device-output = Device output
status-stage-decoded = Decoded audio
status-stage-jitter-resample = Jitter buffer and resampling
status-stage-provider-dsp-output = Provider processing output
status-stage-native-ring-output = Audio buffer output
status-stage-provider-dsp-pcm-output = Processed peer audio
status-stage-station-mix-input = Station mix input
status-stage-link-mix-input = Link mix input
status-stage-mix-minus = Mix excluding this peer
status-stage-opus-encoder-input = Opus encoder input
status-stage-rtp-transport = Encoded RTP transport
status-controller-health = Controller health
status-port-summaries = Port summaries
status-equipment = Equipment and alarms
status-radio-observations = Receive and transmit status
status-receive = Receive
status-transmit = Transmit
status-public-telemetry = Public telemetry
status-transport = Connection diagnostics
status-peer-call = Peer and call status
status-peers = Peers
status-calls = Phone calls
status-no-peers = No peer observations.
status-no-calls = No phone call observations.
status-unnamed-peer = Unnamed peer
status-unnamed-call = Unnamed call
status-unnamed-equipment = Unnamed equipment
status-unnamed-interface = Unnamed interface
status-unnamed-telemetry = Telemetry
status-unnamed-path = Audio path
status-registrations = Account registrations
status-peer-name = { $type } · { $node }
status-system-resources = Site resources
status-feed-denied = Access to this status view was denied.
status-refreshed = Status snapshot refreshed.
status-column-detail = Detail
status-column-indicator = Indicator
status-column-signal = Signal
status-column-reading = Reading
status-column-condition = Condition
status-column-state = State
status-column-parameter = Parameter
status-column-telemetry = Telemetry detail
status-column-peer = Peer detail
status-column-call = Call detail
status-column-registration = Registration detail
status-column-metric = Metric
status-column-direction = Direction
status-column-rate = Rate
status-column-meter = Meter
status-column-level = Level
status-meter-readings = Audio meter readings
status-frequency-mode = Frequency and mode
status-telemetry-instance = Telemetry { $name }
status-media-counters = Media counters
status-media-sample = { $name }, sample { $index }
status-resource-group = { $group } { $resource }
status-interface = Network interface { $name }
status-phone-patch-service = PhonePatch
status-link-registration = Link service registration
status-registration-name = { $service } · { $name }
status-meter-stale = Meter readings are stale.
status-meter-warming = Collecting meter samples.
status-meter-fault = Meter readings are unavailable due to a fault.
