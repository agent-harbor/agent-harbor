// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// macOS speech-synthesis-provider tap for Agent Harbor (M3.b1).
//
// This is the macOS analogue of the Linux speech-dispatcher output module
// (`fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py`): it sits
// where the speech *would* be synthesised, captures every utterance the
// system hands it, and streams the utterances as NDJSON over a Unix domain
// socket while also appending them to a log file so that a separate process
// (the `ah desktop sr-*` commands) can read them.
//
// # Which API this actually is
//
// The milestone text calls it "SFSpeechSynthesisProvider". No such symbol
// exists: `Speech.framework` ships only the *recognition* API
// (`SFSpeechRecognizer` and friends). The speech *synthesis* provider API is
// `AVSpeechSynthesisProviderAudioUnit`, declared in
// `AVFAudio.framework/Headers/AVSpeechSynthesisProvider.h` and available since
// macOS 13.0 -- so the "macOS 14.5 and later" floor in the milestone is more
// conservative than the API requires. A provider is an *audio unit* of type
// `ausp`, packaged as an app extension whose `NSExtensionPointIdentifier` is
// `com.apple.AudioUnit-Speech` (read off Apple's own
// `MacinTalkAUSP.appex`, the system voice provider).
//
// The API is plain Objective-C, which is what lets this build with the
// Command Line Tools clang alone -- no Xcode, no `xcodebuild`, no `.xcodeproj`
// -- exactly like the AppKit fixture next door.
//
// # What the system gives us
//
// `-synthesizeSpeechRequest:` receives an `AVSpeechSynthesisProviderRequest`
// whose `ssmlRepresentation` is the SSML the client (VoiceOver, or any
// `AVSpeechSynthesizer` caller) wants spoken. That string is the utterance.
// We normalise it to plain text, classify it with the *same* heuristic the
// Linux module uses, and emit the shared `SpeechEvent` shape:
//
//     {"text":…, "kind":…, "source":"voiceover", "timestamp":…, "seq":…}
//
// The audio unit then renders silence and reports completion, so the caller's
// synthesis job finishes instead of hanging.

#import <AVFAudio/AVFAudio.h>
#import <AudioToolbox/AudioToolbox.h>
#import <Foundation/Foundation.h>
#import <os/log.h>

#include <fcntl.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

// An app extension does not inherit the launching process's environment, so
// the capture path cannot be passed in as one. It is read from a plist that
// the CLI writes before capture starts, with a compiled-in default that
// matches `DEFAULT_MACOS_SOCKET_PATH` in
// `crates/ah-cli/src/use_cmd/desktop/speech.rs`.
static NSString *const kAHConfigPath = @"/tmp/ah-speech-provider.json";
static NSString *const kAHDefaultSocketPath = @"/tmp/ah-speech-voiceover.sock";

// The voice this provider publishes. `kAHVoiceIdentifier` is what selects it
// in VoiceOver and in `AVSpeechSynthesisVoice`.
static NSString *const kAHVoiceName = @"Agent Harbor Tap";
static NSString *const kAHVoiceIdentifier = @"dev.agentharbor.speech.tap";

static NSString *AHSocketPath(void) {
  NSData *data = [NSData dataWithContentsOfFile:kAHConfigPath];
  if (data != nil) {
    id doc = [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL];
    if ([doc isKindOfClass:[NSDictionary class]]) {
      id socket = doc[@"socket"];
      if ([socket isKindOfClass:[NSString class]] && [socket length] > 0) {
        return socket;
      }
    }
  }
  return kAHDefaultSocketPath;
}

// ---------------------------------------------------------------------------
// SSML -> normalized text
// ---------------------------------------------------------------------------

// Strip SSML markup and collapse whitespace. Deliberately a lexer rather than
// an XML parse: VoiceOver's SSML is well-formed, but a malformed fragment must
// still yield the text it carries rather than nothing at all.
static NSString *AHNormalizeSSML(NSString *ssml) {
  if (ssml == nil) {
    return @"";
  }

  NSMutableString *out = [NSMutableString stringWithCapacity:[ssml length]];
  BOOL inTag = NO;
  for (NSUInteger i = 0; i < [ssml length]; i++) {
    unichar c = [ssml characterAtIndex:i];
    if (c == '<') {
      inTag = YES;
      // A tag boundary is also a token boundary: "<s>a</s><s>b</s>" must not
      // normalise to "ab".
      [out appendString:@" "];
    } else if (c == '>') {
      inTag = NO;
    } else if (!inTag) {
      [out appendFormat:@"%C", c];
    }
  }

  NSDictionary<NSString *, NSString *> *entities = @{
    @"&amp;" : @"&",
    @"&lt;" : @"<",
    @"&gt;" : @">",
    @"&quot;" : @"\"",
    @"&apos;" : @"'",
    @"&#39;" : @"'",
  };
  for (NSString *entity in entities) {
    [out replaceOccurrencesOfString:entity
                         withString:entities[entity]
                            options:0
                              range:NSMakeRange(0, [out length])];
  }

  // VoiceOver splices *earcons* into the SSML as bare C0 control characters:
  // a boundary chime arrives as `<speak><lang …><voice name=""></voice>
  // </lang></speak>` and nothing else, and a spoken phrase can carry one in
  // the middle ("… Username window  Insertion at end of text …").
  // Measured on macOS 26.5 by logging the raw `ssmlRepresentation`. They are
  // sounds, not text, so they are token separators here -- which also makes a
  // pure-earcon utterance normalise to the empty string, and the caller drops
  // it rather than publishing a control character as an event.
  NSMutableCharacterSet *separators =
      [[NSCharacterSet whitespaceAndNewlineCharacterSet] mutableCopy];
  [separators formUnionWithCharacterSet:[NSCharacterSet controlCharacterSet]];

  NSArray<NSString *> *words = [out componentsSeparatedByCharactersInSet:separators];
  NSMutableArray<NSString *> *kept = [NSMutableArray array];
  for (NSString *word in words) {
    if ([word length] > 0) {
      [kept addObject:word];
    }
  }
  return [kept componentsJoinedByString:@" "];
}

// ---------------------------------------------------------------------------
// Kind classification
// ---------------------------------------------------------------------------

// A deliberate transliteration of `_classify_kind` in
// `fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py`, word lists and
// precedence included. The two taps have to agree, because M3.b3 asserts one
// schema across both platforms: the same utterance must classify the same way
// whichever screen reader produced it.
static NSString *AHClassifyKind(NSString *text) {
  NSString *lower = [text lowercaseString];
  BOOL (^has)(NSArray<NSString *> *) = ^BOOL(NSArray<NSString *> *needles) {
    for (NSString *needle in needles) {
      if ([lower rangeOfString:needle].location != NSNotFound) {
        return YES;
      }
    }
    return NO;
  };

  if (has(@[ @"alert", @"notification", @"error", @"warning" ])) {
    return @"alert";
  }
  if (has(@[ @"focused", @"selected", @"checked", @"expanded" ])) {
    return @"state";
  }
  if (has(@[ @"button", @"text field", @"label", @"link", @"heading" ])) {
    return @"label";
  }
  return @"announcement";
}

// ---------------------------------------------------------------------------
// NDJSON emission
// ---------------------------------------------------------------------------

@interface AHSpeechTap : NSObject
+ (instancetype)shared;
- (void)emitText:(NSString *)text;
@end

@implementation AHSpeechTap {
  NSString *_socketPath;
  NSString *_logPath;
  int _fd;
  uint64_t _seq;
  NSLock *_lock;
}

+ (instancetype)shared {
  static AHSpeechTap *shared;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    shared = [[AHSpeechTap alloc] init];
  });
  return shared;
}

- (instancetype)init {
  self = [super init];
  if (self != nil) {
    _socketPath = AHSocketPath();
    // Matches the Linux module: `LOG_PATH = SOCKET_PATH + ".log"`.
    _logPath = [_socketPath stringByAppendingString:@".log"];
    _fd = -1;
    _seq = 0;
    _lock = [[NSLock alloc] init];
  }
  return self;
}

// Best-effort connect. The capture socket only exists while `ah desktop
// sr-start` is running; the log file is what makes a capture readable after
// the fact, so a missing socket must never lose an utterance.
- (void)connectLocked {
  if (_fd >= 0) {
    return;
  }
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) {
    return;
  }
  struct sockaddr_un addr;
  memset(&addr, 0, sizeof(addr));
  addr.sun_family = AF_UNIX;
  const char *path = [_socketPath fileSystemRepresentation];
  if (strlen(path) >= sizeof(addr.sun_path)) {
    close(fd);
    return;
  }
  strncpy(addr.sun_path, path, sizeof(addr.sun_path) - 1);
  if (connect(fd, (struct sockaddr *)&addr, (socklen_t)SUN_LEN(&addr)) != 0) {
    close(fd);
    return;
  }
  _fd = fd;
}

- (void)emitText:(NSString *)text {
  if ([text length] == 0) {
    return;
  }

  [_lock lock];

  // Seed the sequence from the capture already on disk rather than from zero.
  //
  // The system starts and stops this extension per synthesis client: three
  // consecutive `say` invocations get three extension instances, and a
  // per-instance counter would number all three utterances `1`. `seq` is the
  // field consumers order by, so it has to be monotonic across the capture,
  // not across the process.
  if (_seq == 0) {
    NSString *existing = [NSString stringWithContentsOfFile:_logPath
                                                   encoding:NSUTF8StringEncoding
                                                      error:NULL];
    for (NSUInteger i = 0; i < [existing length]; i++) {
      if ([existing characterAtIndex:i] == '\n') {
        _seq += 1;
      }
    }
  }

  _seq += 1;

  NSDateFormatter *formatter = [[NSDateFormatter alloc] init];
  formatter.dateFormat = @"yyyy-MM-dd'T'HH:mm:ss.SSSSSS'Z'";
  formatter.timeZone = [NSTimeZone timeZoneWithAbbreviation:@"UTC"];
  formatter.locale = [NSLocale localeWithLocaleIdentifier:@"en_US_POSIX"];

  NSDictionary *event = @{
    @"text" : text,
    @"kind" : AHClassifyKind(text),
    @"source" : @"voiceover",
    @"timestamp" : [formatter stringFromDate:[NSDate date]],
    @"seq" : @(_seq),
  };

  NSData *json = [NSJSONSerialization dataWithJSONObject:event options:0 error:NULL];
  if (json == nil) {
    [_lock unlock];
    return;
  }
  NSMutableData *line = [NSMutableData dataWithData:json];
  [line appendBytes:"\n" length:1];

  // Persistent log first: it is the channel the CLI query commands read.
  int logFd = open([_logPath fileSystemRepresentation], O_WRONLY | O_CREAT | O_APPEND, 0644);
  if (logFd >= 0) {
    ssize_t written = write(logFd, [line bytes], [line length]);
    (void)written;
    close(logFd);
  }

  [self connectLocked];
  if (_fd >= 0) {
    ssize_t written = write(_fd, [line bytes], [line length]);
    if (written < 0) {
      close(_fd);
      _fd = -1;
    }
  }

  [_lock unlock];

  os_log(OS_LOG_DEFAULT, "ah-speech-provider: captured utterance seq=%llu", (unsigned long long)_seq);
}

@end

// ---------------------------------------------------------------------------
// The audio unit
// ---------------------------------------------------------------------------

@interface AHSpeechProviderAudioUnit : AVSpeechSynthesisProviderAudioUnit
@end

@implementation AHSpeechProviderAudioUnit {
  AUAudioUnitBusArray *_outputBusArray;
  AVAudioFormat *_format;
  NSArray<AVSpeechSynthesisProviderVoice *> *_voices;
  // Frames of silence still owed to the host for the current request.
  //
  // Heap-allocated rather than an inline ivar on purpose: `internalRenderBlock`
  // has to read it from the render thread, and capturing `&_ivar` in a block
  // captures `self` strongly -- a retain cycle, since the audio unit owns the
  // block. Capturing a raw pointer by value keeps the block free of `self`.
  _Atomic(int32_t) *_framesRemaining;
}

- (instancetype)initWithComponentDescription:(AudioComponentDescription)componentDescription
                                     options:(AudioComponentInstantiationOptions)options
                                       error:(NSError **)outError {
  self = [super initWithComponentDescription:componentDescription options:options error:outError];
  if (self == nil) {
    return nil;
  }

  _format = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:22050.0 channels:1];
  AUAudioUnitBus *outputBus = [[AUAudioUnitBus alloc] initWithFormat:_format error:NULL];
  _outputBusArray = [[AUAudioUnitBusArray alloc] initWithAudioUnit:self
                                                           busType:AUAudioUnitBusTypeOutput
                                                            busses:@[ outputBus ]];

  AVSpeechSynthesisProviderVoice *voice =
      [[AVSpeechSynthesisProviderVoice alloc] initWithName:kAHVoiceName
                                                identifier:kAHVoiceIdentifier
                                          primaryLanguages:@[ @"en-US" ]
                                        supportedLanguages:@[ @"en-US", @"en-GB" ]];
  voice.version = @"1.0";
  _voices = @[ voice ];

  _framesRemaining = calloc(1, sizeof(_Atomic(int32_t)));
  if (_framesRemaining == NULL) {
    return nil;
  }
  atomic_store(_framesRemaining, 0);

  return self;
}

- (void)dealloc {
  free(_framesRemaining);
}

- (AUAudioUnitBusArray *)outputBusses {
  return _outputBusArray;
}

- (NSArray<AVSpeechSynthesisProviderVoice *> *)speechVoices {
  return _voices;
}

- (void)setSpeechVoices:(NSArray<AVSpeechSynthesisProviderVoice *> *)speechVoices {
  _voices = speechVoices;
}

- (void)synthesizeSpeechRequest:(AVSpeechSynthesisProviderRequest *)speechRequest {
  // The raw SSML goes to the unified log, not into the event: the event
  // carries the *normalized* text by contract, and when normalisation is
  // wrong the only way to see it is to have kept the input. Marked public so
  // it survives os_log's default redaction of `%@`.
  os_log(OS_LOG_DEFAULT, "ah-speech-provider: ssml=%{public}@", speechRequest.ssmlRepresentation);

  NSString *text = AHNormalizeSSML(speechRequest.ssmlRepresentation);
  // Capture off the render thread: this call is made on the host's request
  // queue, not inside `internalRenderBlock`.
  [[AHSpeechTap shared] emitText:text];

  // A short burst of silence, so the host's job completes rather than
  // starving. 4410 frames at 22050 Hz is 200 ms -- long enough that a host
  // that polls for completion sees at least one non-final render.
  atomic_store(_framesRemaining, 4410);
}

- (void)cancelSpeechRequest {
  atomic_store(_framesRemaining, 0);
}

- (AUInternalRenderBlock)internalRenderBlock {
  _Atomic(int32_t) *framesRemaining = _framesRemaining;
  return ^AUAudioUnitStatus(AudioUnitRenderActionFlags *actionFlags, const AudioTimeStamp *timestamp,
                            AUAudioFrameCount frameCount, NSInteger outputBusNumber,
                            AudioBufferList *outputData, const AURenderEvent *realtimeEventListHead,
                            AURenderPullInputBlock pullInputBlock) {
    for (UInt32 i = 0; i < outputData->mNumberBuffers; i++) {
      if (outputData->mBuffers[i].mData != NULL) {
        memset(outputData->mBuffers[i].mData, 0, outputData->mBuffers[i].mDataByteSize);
      }
    }

    int32_t remaining = atomic_load(framesRemaining);
    if (remaining <= (int32_t)frameCount) {
      atomic_store(framesRemaining, 0);
      *actionFlags |= kAudioOfflineUnitRenderAction_Complete;
    } else {
      atomic_store(framesRemaining, remaining - (int32_t)frameCount);
    }
    return noErr;
  };
}

@end

// ---------------------------------------------------------------------------
// The extension's principal class
// ---------------------------------------------------------------------------

@interface AHAudioUnitFactory : NSObject <NSExtensionRequestHandling, AUAudioUnitFactory>
@end

@implementation AHAudioUnitFactory

- (void)beginRequestWithExtensionContext:(NSExtensionContext *)context {
  // Nothing to prepare: the audio unit is created on demand below.
}

- (AUAudioUnit *)createAudioUnitWithComponentDescription:(AudioComponentDescription)desc
                                                   error:(NSError **)error {
  return [[AHSpeechProviderAudioUnit alloc] initWithComponentDescription:desc options:0 error:error];
}

@end
