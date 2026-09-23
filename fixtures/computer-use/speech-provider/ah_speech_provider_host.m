// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Container application for the Agent Harbor speech-synthesis-provider tap
// (M3.b1), and the diagnostic that measures what the system did with it.
//
// An app extension is not independently installable -- it is discovered
// inside a containing bundle's `Contents/PlugIns` -- so something has to be
// the container. Rather than make that an empty stub, this binary is also the
// probe the tests use, so every claim about registration is a claim about the
// same bundle the system actually loaded.
//
// Subcommands:
//
//   voices            Ask the system to re-scan providers, then print every
//                     AVSpeechSynthesisVoice whose identifier matches this
//                     provider's, as JSON. Empty array => the extension is
//                     not registered, whatever `pluginkit` says.
//
//   write <text>      Synthesise <text> through the tap voice with
//                     -[AVSpeechSynthesizer writeUtterance:toBufferCallback:].
//                     This is the *offline* render path: it needs no audio
//                     output device, which is what makes it usable in a
//                     --no-graphics guest. Exits non-zero if the voice cannot
//                     be resolved.
//
//   speak <text>      Same, through -[AVSpeechSynthesizer speakUtterance:],
//                     i.e. the path that drives a real output device.

#import <AVFAudio/AVFAudio.h>
#import <Foundation/Foundation.h>

static NSString *const kAHVoiceIdentifier = @"dev.agentharbor.speech.tap";

static void AHPrint(NSString *format, ...) {
  va_list args;
  va_start(args, format);
  NSString *line = [[NSString alloc] initWithFormat:format arguments:args];
  va_end(args);
  fprintf(stdout, "%s\n", [line UTF8String]);
  fflush(stdout);
}

// The system does not publish the provider's own voice identifier verbatim:
// it namespaces it under the extension's bundle identifier, so
// `dev.agentharbor.speech.tap` surfaces as
// `dev.agentharbor.computer-use.speech-provider.tap.dev.agentharbor.speech.tap`.
// Match on the suffix rather than hardcoding the composed form.
static AVSpeechSynthesisVoice *AHFindTapVoice(void) {
  for (AVSpeechSynthesisVoice *voice in [AVSpeechSynthesisVoice speechVoices]) {
    if ([voice.identifier hasSuffix:kAHVoiceIdentifier]) {
      return voice;
    }
  }
  return nil;
}

static int AHCommandVoices(void) {
  [AVSpeechSynthesisProviderVoice updateSpeechVoices];
  // updateSpeechVoices is asynchronous with respect to the voice list the
  // process has already cached, so give the re-scan a moment and re-read.
  [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:2.0]];

  NSMutableArray *found = [NSMutableArray array];
  for (AVSpeechSynthesisVoice *voice in [AVSpeechSynthesisVoice speechVoices]) {
    if ([voice.identifier hasPrefix:@"dev.agentharbor."]) {
      [found addObject:@{
        @"identifier" : voice.identifier,
        @"name" : voice.name ?: @"",
        @"language" : voice.language ?: @"",
        @"quality" : @(voice.quality),
      }];
    }
  }
  NSData *json = [NSJSONSerialization dataWithJSONObject:found options:0 error:NULL];
  AHPrint(@"%@", [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding]);
  return [found count] > 0 ? 0 : 1;
}

static int AHSynthesize(NSString *text, BOOL offline) {
  AVSpeechSynthesisVoice *voice = AHFindTapVoice();
  if (voice == nil) {
    AHPrint(@"AH-ERROR voice '%@' is not published by the system", kAHVoiceIdentifier);
    return 2;
  }

  AVSpeechUtterance *utterance = [AVSpeechUtterance speechUtteranceWithString:text];
  utterance.voice = voice;

  AVSpeechSynthesizer *synth = [[AVSpeechSynthesizer alloc] init];
  __block BOOL done = NO;
  __block NSUInteger buffers = 0;

  if (offline) {
    [synth writeUtterance:utterance
        toBufferCallback:^(AVAudioBuffer *buffer) {
          buffers += 1;
          AVAudioPCMBuffer *pcm = (AVAudioPCMBuffer *)buffer;
          if (![pcm isKindOfClass:[AVAudioPCMBuffer class]] || pcm.frameLength == 0) {
            done = YES;
          }
        }];
  } else {
    [synth speakUtterance:utterance];
  }

  NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:20.0];
  while (!done && [deadline timeIntervalSinceNow] > 0) {
    [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode
                             beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.2]];
    if (!offline && ![synth isSpeaking] && buffers == 0 &&
        [deadline timeIntervalSinceNow] < 17.0) {
      done = YES;
    }
  }

  AHPrint(@"AH-SYNTHESIZED buffers=%lu", (unsigned long)buffers);
  return 0;
}

int main(int argc, const char *argv[]) {
  @autoreleasepool {
    NSString *command = argc > 1 ? [NSString stringWithUTF8String:argv[1]] : @"voices";

    if ([command isEqualToString:@"voices"]) {
      return AHCommandVoices();
    }
    if ([command isEqualToString:@"write"] || [command isEqualToString:@"speak"]) {
      if (argc < 3) {
        AHPrint(@"usage: ah-speech-provider %@ <text>", command);
        return 64;
      }
      return AHSynthesize([NSString stringWithUTF8String:argv[2]],
                          [command isEqualToString:@"write"]);
    }

    AHPrint(@"usage: ah-speech-provider {voices|write <text>|speak <text>}");
    return 64;
  }
}
