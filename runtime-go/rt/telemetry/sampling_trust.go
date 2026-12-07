package telemetry

// sampling_trust.go — the code opt-in that lets an inbound traceparent
// decide trace sampling (v0.33.0). Kept in a file every build includes,
// because ApplyConfig (rt/sky_config.go) sets it in every build; the
// sampler that reads it is in otel.go (skySampler).

import "sync/atomic"

// trustRemoteParent is the code opt-in,
// `Sky.Config.withTelemetryTrustRemoteSampling`. There is no env switch.
var trustRemoteParent atomic.Bool

// SetTrustRemoteParentSampling records the code opt-in. A tracer built
// after the call uses it.
func SetTrustRemoteParentSampling(on bool) { trustRemoteParent.Store(on) }

// TrustRemoteParentSampling reports the code opt-in.
func TrustRemoteParentSampling() bool { return trustRemoteParent.Load() }
