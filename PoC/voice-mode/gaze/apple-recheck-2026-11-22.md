# Apple re-check: does any API give an app continuous gaze? (VUC-E5)

<!-- cspell:words visionOS iPadOS ARKit RealityKit TrueDepth CloudXR foveated Foveated foveation lookAtPoint foveating -->

- **Checked:** 2026-11-22, against Apple's developer documentation as served
  that day (developer.apple.com). No build, no device.
- **Question** (VUC-E5, Eye-Tracking.md Q-C5): for each current visionOS and
  iOS release, does any API give an app continuous gaze data, meaning where
  the user is looking, continuously?
- **Threshold** (approved 2026-11-22 by Zahary Karadjov): a yes or no per
  release, each with a citation.

## Current releases on 2026-11-22

From Apple's developer release list,
<https://developer.apple.com/news/releases/>:

| Platform | Release                                                | Date       |
| -------- | ------------------------------------------------------ | ---------- |
| visionOS | 27.2.1 (24N124)                                        | 2026-11-09 |
| visionOS | 27.3 beta 2 (24N5298d)                                 | 2026-11-16 |
| iOS      | 27.2.1 (24B156; 24B91034)                              | 2026-11-09 |
| iOS      | 27.3 beta 2 v2 (24C5049f)                              | 2026-11-19 |
| iOS      | 18.7.12 (22H390), older devices                        | 2026-11-09 |
| iPadOS   | 27.2.1 (24B156), and 26.7.3 (23H131) for older devices | 2026-11-09 |

visionOS 27.0 shipped on 2026-09-14. No visionOS 26.x update appears in
October or November 2026, so visionOS 26 is not counted as current.

## Answers

| Release                                        | Continuous gaze for an app?                             | Why, with Apple's documentation                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ---------------------------------------------- | ------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **visionOS 27.2.1**                            | **No**                                                  | The system keeps gaze from apps: "the system provides a way to automatically alter a view's appearance when someone looks at it, without your app ever knowing what the user is looking at" ([Adopting best practices for privacy](https://developer.apple.com/documentation/visionos/adopting-best-practices-for-privacy)). "visionOS doesn't provide direct information about where people are looking before they tap", and custom hover effects run "in a process that's outside of your software's process" ([HIG: Eyes](https://developer.apple.com/design/human-interface-guidelines/eyes)). ARKit on visionOS has no gaze or eye provider among its data providers ([ARKit `DataProvider`](https://developer.apple.com/documentation/arkit/dataprovider)). One restricted exception, below: Foveated Streaming provider extensions. |
| **visionOS 27.3 beta 2**                       | **No**                                                  | As 27.2.1; its release notes add nothing on gaze, eyes or hover ([visionOS 27.3 beta 2 release notes](https://developer.apple.com/documentation/visionos-release-notes/visionos-27_3-release-notes)). Neither do the 27.2 notes ([visionOS 27.2 release notes](https://developer.apple.com/documentation/visionos-release-notes/visionos-27_2-release-notes)).                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| **iOS / iPadOS 27.2.1**                        | **Yes** (an estimate in face space, not a screen point) | ARKit face tracking gives an app, every frame, `ARFaceAnchor.lookAtPoint`, "a position in face coordinate space estimating the direction of the face's gaze", with the left and right eye transforms; available iOS 12.0 and later, not deprecated ([`lookAtPoint`](https://developer.apple.com/documentation/arkit/arfaceanchor/lookatpoint)). It needs a device with the Apple Neural Engine (iOS 14 and later) or a TrueDepth camera, and a privacy policy for face data ([`ARFaceTrackingConfiguration`](https://developer.apple.com/documentation/arkit/arfacetrackingconfiguration)). The app projects the direction onto the screen itself.                                                                                                                                                                                          |
| **iOS / iPadOS 27.3 beta 2**                   | **Yes** (as 27.2.1)                                     | Same API, unchanged in the current documentation ([`lookAtPoint`](https://developer.apple.com/documentation/arkit/arfaceanchor/lookatpoint)). Apple's iOS 27 overview names no new gaze or eye-tracking API ([What's new in iOS 27](https://developer.apple.com/ios/whats-new/)).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| **iOS 18.7.12, iPadOS 26.7.3** (older devices) | **Yes** (as 27.2.1)                                     | `lookAtPoint` is available from iOS and iPadOS 12.0 ([`lookAtPoint`](https://developer.apple.com/documentation/arkit/arfaceanchor/lookatpoint)).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

### The restricted visionOS exception: Foveated Streaming providers

New in visionOS 27.0, a **Foveated Streaming provider extension** receives
gaze data:

- `FoveatedStreamingProviderFocusRegion` is "Eye input data that describes
  the approximate region that the end user is looking, relative to the
  device pose": a gaze `direction` in device-relative coordinates, the
  estimated `distance` to the focal point, and a `timestamp`; visionOS 27.0
  and later
  ([`FoveatedStreamingProviderFocusRegion`](https://developer.apple.com/documentation/foveatedstreaming/foveatedstreamingproviderfocusregion)).
- The provider reads it as `latestFocusRegion`, "The latest eye input data,
  to be used to enable foveated streaming"
  ([`latestFocusRegion`](https://developer.apple.com/documentation/foveatedstreaming/foveatedstreamingprovidercontext/latestfocusregion);
  [`FoveatedStreamingProviderContext`](https://developer.apple.com/documentation/foveatedstreaming/foveatedstreamingprovidercontext)).
- A provider needs `com.apple.developer.foveated-streaming-provider`, "An
  entitlement that allows other apps to use privacy-sensitive foveation data
  for streaming from remote endpoints to Apple Vision Pro", and "Use of this
  entitlement requires Apple approval"
  ([entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.foveated-streaming-provider);
  [`FoveatedStreamingExtension`](https://developer.apple.com/documentation/foveatedstreaming/foveatedstreamingextension)).
- The host app does not get it: its input capabilities are accessory
  tracking, hand tracking and the microphone, not gaze
  ([`InputCapability`](https://developer.apple.com/documentation/foveatedstreaming/foveatedstreamingsession/inputcapability)),
  the person is asked before "sharing information about the approximate
  region where they're looking", and "visionOS displays streamed content
  directly so that it isn't accessible to your app process"
  ([Creating a foveated streaming client](https://developer.apple.com/documentation/foveatedstreaming/creating-a-foveated-streaming-client-on-visionos)).
  The framework itself dates from visionOS 26.4
  ([Foveated Streaming](https://developer.apple.com/documentation/foveatedstreaming)).

Why the answer stays **No**: the data goes only to a streaming provider
extension that Apple approves individually, its stated purpose is to foveate
a video stream, and the app that hosts the session never receives it. Using
it to pair speech with what the user reads would be a different purpose
from the one the entitlement is granted for, which is the "working around a
platform's gaze privacy restrictions" that Eye-Tracking.md lists as a
Non-Goal. If the operator counts a provider extension as "an app", the
visionOS answers become "yes, restricted to Apple-approved streaming
providers"; this report does not.

### Other things checked, none of which gives an app gaze

- **Look to Scroll** (SwiftUI `ScrollInputKind.look`, visionOS 26.0 and
  later): "by looking at the edge of a scroll view the content can
  automatically scroll"; an opt-in behaviour the system performs
  ([`look`](https://developer.apple.com/documentation/swiftui/scrollinputkind/look)).
  The app sees only the scroll, a coarse and indirect signal.
- **Siri activation by looking** (visionOS 27): "You can now activate Siri by
  looking at the Siri 'orb' and speaking"; a system feature
  ([visionOS 27 release notes](https://developer.apple.com/documentation/visionos-release-notes/visionos-27-release-notes)).
- **WWDC26:** the visionOS session and guide name Foveated Streaming as the
  only gaze-related developer feature; no gaze API for apps
  ([Build next-generation experiences with visionOS 27](https://developer.apple.com/videos/play/wwdc2026/287/);
  [What's new in visionOS 27](https://developer.apple.com/wwdc26/guides/visionos/);
  [Use foveated streaming to bring immersive content to visionOS](https://developer.apple.com/videos/play/wwdc2026/286/)).
- **Eye Tracking accessibility on iPhone and iPad** (since iOS 18): a system
  input method that drives Dwell Control; "all data used to set up and
  control this feature is kept securely on device"
  ([Apple Newsroom, 2024-05-15](https://www.apple.com/newsroom/2024/05/apple-announces-new-accessibility-features-including-eye-tracking/);
  not a developer.apple.com page; no developer API for it was found there).
  The iOS 27 release notes list no ARKit, face-tracking or eye-tracking
  change ([iOS & iPadOS 27 release notes](https://developer.apple.com/documentation/ios-ipados-release-notes/ios-ipados-27-release-notes)).

## What changes in Eye-Tracking.md § Platforms and Hardware

Not edited (spec changes need the operator's approval). Proposed:

1. **The visionOS row.** Its evidence is developer-forum threads and Unity's
   documentation; Apple's own documentation now says the same thing and
   should be the citation. The row also misses the Foveated Streaming
   exception. Proposed "What it gives an app": "**no continuous gaze**: the
   system applies hover effects outside the app process, 'without your app
   ever knowing what the user is looking at'
   ([privacy best practices](https://developer.apple.com/documentation/visionos/adopting-best-practices-for-privacy);
   [HIG: Eyes](https://developer.apple.com/design/human-interface-guidelines/eyes)).
   Since visionOS 27.0 an Apple-approved Foveated Streaming provider
   extension receives a gaze direction for foveating a stream
   ([`FoveatedStreamingProviderFocusRegion`](https://developer.apple.com/documentation/foveatedstreaming/foveatedstreamingproviderfocusregion));
   the host app does not, and other uses are outside the entitlement's
   purpose." Proposed status: "**not available**; re-checked 2026-11-22
   against visionOS 27.2.1 and 27.3 beta 2 (VUC-E5); re-checked each visionOS
   release (Q-C5)".
2. **The ARKit face tracking row.** Still accurate. Add the device rule from
   `ARFaceTrackingConfiguration` (Apple Neural Engine from iOS 14, TrueDepth
   before), and "re-checked 2026-11-22 against iOS 27.2.1 and 27.3 beta 2:
   unchanged".
3. **A note under the table:** "iOS and iPadOS Eye Tracking (accessibility,
   since iOS 18) is a system input method with no app API; it gives apps no
   gaze."
4. **The table's date line** ("read 2026-11-20") gains "visionOS and iOS rows
   re-checked 2026-11-22 (VUC-E5)".

None of this changes the conclusion the spec draws: no `os_gaze` source on
Apple platforms for Agent Harbor today, and the iOS/iPadOS route stays
deferred because Agent Harbor has no app there.
