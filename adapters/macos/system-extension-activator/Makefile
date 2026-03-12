# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Makefile for activate-system-extension CLI utility

CC = clang
CFLAGS = -Wall -Wextra -O2
FRAMEWORKS = -framework Foundation -framework SystemExtensions
TARGET = activate-system-extension
SOURCE = main.m

# Build for both arm64 and x86_64 (universal binary)
all: $(TARGET)-arm64 $(TARGET)-x64

$(TARGET)-arm64: $(SOURCE)
	$(CC) $(CFLAGS) -arch arm64 $(FRAMEWORKS) -o $@ $<
	strip $@
	codesign -s - $@ || true

$(TARGET)-x64: $(SOURCE)
	$(CC) $(CFLAGS) -arch x86_64 $(FRAMEWORKS) -o $@ $<
	strip $@
	codesign -s - $@ || true

# Universal binary (optional, currently we ship separate binaries)
$(TARGET): $(SOURCE)
	$(CC) $(CFLAGS) -arch arm64 -arch x86_64 $(FRAMEWORKS) -o $@ $<
	codesign -s - $@ || true

clean:
	rm -f $(TARGET) $(TARGET)-arm64 $(TARGET)-x64

.PHONY: all clean
