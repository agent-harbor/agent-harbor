/* stackable_linux_bodypatch.c — VENDORED (verbatim) from nim-stackable-hooks.
 *
 * Absolute-jump body-patch + instruction-aware trampoline + x86-64 length
 * decoder primitives, extracted from the `{.emit: """ … """}` block of
 *   nim-stackable-hooks/src/stackable_hooks/platform/linux_raw_syscalls.nim
 * at commit 1747fb5eb6ec14cc9cacd1274675f121f44f298f.
 *
 * See VENDORED.md in this directory for full provenance, the subset rationale,
 * and the license note. The primitives below are reproduced VERBATIM so that
 * SBI-H1 REUSES the proven instruction-aware relocation rather than
 * re-deriving it.
 *
 * ---------------------------------------------------------------------------
 * MIT License
 *
 * Copyright (c) Metacraft Labs
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to deal
 * in the Software without restriction, including without limitation the rights
 * to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 * OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 * SOFTWARE.
 * ---------------------------------------------------------------------------
 */

#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <unistd.h>
#include <sys/mman.h>
#include <sys/syscall.h>

/* ===== enums (verbatim) ================================================== */

enum {
  STACKABLE_LINUX_PATCH_OK = 0,
  STACKABLE_LINUX_PATCH_UNSUPPORTED_PLATFORM = 1,
  STACKABLE_LINUX_PATCH_UNSUPPORTED_ARCHITECTURE = 2,
  STACKABLE_LINUX_PATCH_INVALID_ARGUMENT = 3,
  STACKABLE_LINUX_PATCH_SYMBOL_NOT_FOUND = 4,
  STACKABLE_LINUX_PATCH_ALREADY_PATCHED = 5,
  STACKABLE_LINUX_PATCH_MPROTECT_FAILED = 6,
  STACKABLE_LINUX_PATCH_PRE_MPROTECT_FAILED = 7,
  STACKABLE_LINUX_PATCH_WRITE_FAILED = 8,
  STACKABLE_LINUX_PATCH_POST_MPROTECT_BACK_FAILED = 9,
  STACKABLE_LINUX_PATCH_RESTORE_FAILED = 10,
  STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION = 11,
  STACKABLE_LINUX_PATCH_TRAMPOLINE_ALLOC_FAILED = 12,
  STACKABLE_LINUX_PATCH_TRAMPOLINE_BUILD_FAILED = 13,
  STACKABLE_LINUX_PATCH_NOT_SYSCALL_SITE = 14
};

enum {
  STACKABLE_LINUX_PATCH_STAGE_NONE = 0,
  STACKABLE_LINUX_PATCH_STAGE_VALIDATE_TARGET = 1,
  STACKABLE_LINUX_PATCH_STAGE_PRE_MPROTECT = 2,
  STACKABLE_LINUX_PATCH_STAGE_WRITE_PATCH = 3,
  STACKABLE_LINUX_PATCH_STAGE_POST_MPROTECT_BACK = 4,
  STACKABLE_LINUX_PATCH_STAGE_COMPLETE = 5
};

/* ===== structs (verbatim) =============================================== */

struct stackable_linux_patch_result {
  int diagnostic;
  int stage;
  int os_errno;
  int patch_live;
  int restore_captured;
  unsigned long target;
  unsigned long replacement;
  unsigned long patch_size;
  unsigned char original[14];
};

struct stackable_linux_trampoline_result {
  int diagnostic;
  int os_errno;
  unsigned long target;
  unsigned long entry;
  unsigned long copied_len;
  unsigned long min_patch_len;
  long unsupported_offset;
};

/* ===== raw syscall / mmap / mprotect (verbatim) ========================= */

long stackable_linux_raw_syscall6(long nr, long a1, long a2, long a3,
                                  long a4, long a5, long a6) {
  long ret;
  register long r10 __asm__("r10") = a4;
  register long r8  __asm__("r8")  = a5;
  register long r9  __asm__("r9")  = a6;
  __asm__ volatile (
    "syscall"
    : "=a"(ret)
    : "0"(nr), "D"(a1), "S"(a2), "d"(a3), "r"(r10), "r"(r8), "r"(r9)
    : "rcx", "r11", "memory"
  );
  return ret;
}

static long stackable_linux_raw_mprotect(uintptr_t addr, size_t len, int prot) {
  return stackable_linux_raw_syscall6((long)SYS_mprotect, (long)addr,
                                      (long)len, (long)prot, 0, 0, 0);
}

static long stackable_linux_raw_mmap(void *addr, size_t len, int prot,
                                     int flags, int fd, long offset) {
  return stackable_linux_raw_syscall6((long)SYS_mmap, (long)addr, (long)len,
                                      (long)prot, (long)flags, (long)fd,
                                      offset);
}

static void stackable_linux_write_abs_jump(unsigned char *p, void *target) {
  p[0] = 0xff; p[1] = 0x25;
  p[2] = 0x00; p[3] = 0x00; p[4] = 0x00; p[5] = 0x00;
  uint64_t addr = (uint64_t)(uintptr_t)target;
  memcpy(p + 6, &addr, sizeof(addr));
}

/* ===== absolute-jump body-patch (verbatim) ============================== */

static void stackable_linux_init_patch_result(
    struct stackable_linux_patch_result *out, void *target, void *replacement,
    int capture_restore) {
  if (out == NULL) return;
  memset(out, 0, sizeof(*out));
  out->diagnostic = STACKABLE_LINUX_PATCH_OK;
  out->stage = STACKABLE_LINUX_PATCH_STAGE_NONE;
  out->target = (unsigned long)(uintptr_t)target;
  out->replacement = (unsigned long)(uintptr_t)replacement;
  out->patch_size = 14;
  out->restore_captured = 0;
  (void)capture_restore;
}

int stackable_linux_patch_absolute_jump_tx(
    void *target, void *replacement, int capture_restore,
    struct stackable_linux_patch_result *out) {
  stackable_linux_init_patch_result(out, target, replacement, capture_restore);
  if (out) out->stage = STACKABLE_LINUX_PATCH_STAGE_VALIDATE_TARGET;
  if (target == NULL || replacement == NULL) {
    if (out) out->diagnostic = STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
    return STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
  }

  long page_size = sysconf(_SC_PAGESIZE);
  if (page_size <= 0) page_size = 4096;
  uintptr_t page_mask = (uintptr_t)(page_size - 1);
  uintptr_t target_addr = (uintptr_t)target;
  uintptr_t start = target_addr & ~page_mask;
  uintptr_t end = (target_addr + 14 + page_mask) & ~page_mask;
  size_t span = (size_t)(end - start);

  if (out) out->stage = STACKABLE_LINUX_PATCH_STAGE_PRE_MPROTECT;
  long mp1 = stackable_linux_raw_mprotect(start, span,
                                          PROT_READ | PROT_WRITE | PROT_EXEC);
  if (mp1 < 0) {
    if (out) {
      out->diagnostic = STACKABLE_LINUX_PATCH_PRE_MPROTECT_FAILED;
      out->os_errno = (int)(-mp1);
    }
    return STACKABLE_LINUX_PATCH_PRE_MPROTECT_FAILED;
  }

  unsigned char *p = (unsigned char *)target;
  if (p[0] == 0xff && p[1] == 0x25 && p[2] == 0x00 && p[3] == 0x00 &&
      p[4] == 0x00 && p[5] == 0x00) {
    long mp_restore = stackable_linux_raw_mprotect(start, span, PROT_READ | PROT_EXEC);
    if (out) {
      out->stage = STACKABLE_LINUX_PATCH_STAGE_VALIDATE_TARGET;
      out->diagnostic = STACKABLE_LINUX_PATCH_ALREADY_PATCHED;
      if (mp_restore < 0) out->os_errno = (int)(-mp_restore);
    }
    return STACKABLE_LINUX_PATCH_ALREADY_PATCHED;
  }

  if (out && capture_restore) {
    memcpy(out->original, p, 14);
    out->restore_captured = 1;
  }

  if (out) out->stage = STACKABLE_LINUX_PATCH_STAGE_WRITE_PATCH;
  stackable_linux_write_abs_jump(p, replacement);
  if (out) out->patch_live = 1;

  if (out) out->stage = STACKABLE_LINUX_PATCH_STAGE_POST_MPROTECT_BACK;
  long mp2 = stackable_linux_raw_mprotect(start, span, PROT_READ | PROT_EXEC);
  if (mp2 < 0) {
    if (out) {
      out->diagnostic = STACKABLE_LINUX_PATCH_POST_MPROTECT_BACK_FAILED;
      out->os_errno = (int)(-mp2);
    }
    return STACKABLE_LINUX_PATCH_POST_MPROTECT_BACK_FAILED;
  }

  if (out) {
    out->stage = STACKABLE_LINUX_PATCH_STAGE_COMPLETE;
    out->diagnostic = STACKABLE_LINUX_PATCH_OK;
  }
  return STACKABLE_LINUX_PATCH_OK;
}

/* ===== x86-64 instruction length decoder (verbatim) =====================
 * This is the instruction-aware relocation machinery the SBI-H1 direction
 * mandates be REUSED (not hand-derived). */

static int stackable_linux_decode_one_x86_64(const unsigned char *p,
                                             size_t max_len,
                                             size_t *out_len) {
  if (p == NULL || out_len == NULL || max_len == 0) {
    return STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
  }

  size_t i = 0;
  int has_operand_prefix = 0;
  int has_rex = 0;
  unsigned char rex = 0;

  for (;;) {
    if (i >= max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    unsigned char b = p[i];
    if (b == 0x66 || b == 0x67 || b == 0xf2 || b == 0xf3) {
      has_operand_prefix = 1;
      i++;
      continue;
    }
    if (b >= 0x40 && b <= 0x4f) {
      has_rex = 1;
      rex = b;
      i++;
      continue;
    }
    break;
  }

  if (i >= max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
  unsigned char op = p[i++];

  if (op == 0x90 || op == 0xc9) {
    *out_len = i;
    return STACKABLE_LINUX_PATCH_OK;
  }
  if ((op >= 0x50 && op <= 0x5f) || op == 0x9c || op == 0x9d) {
    *out_len = i;
    return STACKABLE_LINUX_PATCH_OK;
  }
  if (op == 0xcc ||
      op == 0xc3 || op == 0xcb || op == 0xc2 || op == 0xca ||
      op == 0xe8 || op == 0xe9 || op == 0xeb ||
      (op >= 0x70 && op <= 0x7f)) {
    return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
  }

  if (op >= 0xb8 && op <= 0xbf) {
    size_t imm = (has_rex && (rex & 0x08)) ? 8 : (has_operand_prefix ? 2 : 4);
    if (i + imm > max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    *out_len = i + imm;
    return STACKABLE_LINUX_PATCH_OK;
  }

  if (op == 0x0f) {
    if (i >= max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    unsigned char op2 = p[i++];
    if (op2 == 0x05 || op2 == 0x34 || op2 == 0x35 ||
        (op2 >= 0x80 && op2 <= 0x8f)) {
      return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    }
    return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
  }

  int needs_modrm = 0;
  size_t imm_len = 0;
  switch (op) {
    case 0x01: case 0x03: case 0x09: case 0x0b:
    case 0x21: case 0x23: case 0x29: case 0x2b:
    case 0x31: case 0x33: case 0x39: case 0x3b:
    case 0x63: case 0x85: case 0x87: case 0x89:
    case 0x8b: case 0x8d: case 0x8f:
      needs_modrm = 1;
      break;
    case 0x80:
      needs_modrm = 1; imm_len = 1; break;
    case 0x81:
      needs_modrm = 1; imm_len = 4; break;
    case 0x83:
      needs_modrm = 1; imm_len = 1; break;
    case 0xc7:
      needs_modrm = 1; imm_len = 4; break;
    case 0x68:
      imm_len = 4; break;
    case 0x6a:
      imm_len = 1; break;
    case 0xa1: case 0xa3:
      return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    default:
      return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
  }

  if (needs_modrm) {
    if (i >= max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    unsigned char modrm = p[i++];
    unsigned char mod = (modrm >> 6) & 0x3;
    unsigned char rm = modrm & 0x7;
    if (mod != 3 && rm == 5) {
      return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    }
    if (mod != 3 && rm == 4) {
      if (i >= max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
      unsigned char sib = p[i++];
      unsigned char base = sib & 0x7;
      if (mod == 0 && base == 5) {
        if (i + 4 > max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
        i += 4;
      }
    }
    if (mod == 1) {
      if (i + 1 > max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
      i += 1;
    } else if (mod == 2) {
      if (i + 4 > max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
      i += 4;
    }
  }

  if (i + imm_len > max_len) return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
  *out_len = i + imm_len;
  return STACKABLE_LINUX_PATCH_OK;
}

static int stackable_linux_measure_relocatable_prefix(
    void *target, size_t min_len, size_t max_scan, size_t *out_len,
    long *unsupported_offset) {
  if (out_len) *out_len = 0;
  if (unsupported_offset) *unsupported_offset = -1;
  if (target == NULL || min_len == 0 || out_len == NULL) {
    return STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
  }
  if (max_scan < min_len) max_scan = min_len;

  const unsigned char *p = (const unsigned char *)target;
  size_t copied = 0;
  while (copied < min_len) {
    size_t insn_len = 0;
    int rc = stackable_linux_decode_one_x86_64(p + copied,
                                               max_scan - copied,
                                               &insn_len);
    if (rc != STACKABLE_LINUX_PATCH_OK) {
      if (unsupported_offset) *unsupported_offset = (long)copied;
      return rc;
    }
    if (insn_len == 0 || copied + insn_len > max_scan) {
      if (unsupported_offset) *unsupported_offset = (long)copied;
      return STACKABLE_LINUX_PATCH_UNSUPPORTED_INSTRUCTION;
    }
    copied += insn_len;
  }
  *out_len = copied;
  return STACKABLE_LINUX_PATCH_OK;
}

/* ===== instruction-aware original-instruction trampoline (verbatim) ===== */

static void stackable_linux_init_trampoline_result(
    struct stackable_linux_trampoline_result *out, void *target,
    size_t min_patch_len) {
  if (out == NULL) return;
  memset(out, 0, sizeof(*out));
  out->diagnostic = STACKABLE_LINUX_PATCH_OK;
  out->target = (unsigned long)(uintptr_t)target;
  out->min_patch_len = (unsigned long)min_patch_len;
  out->unsupported_offset = -1;
}

int stackable_linux_measure_original_trampoline(void *target,
                                                unsigned long min_patch_len,
                                                unsigned long max_scan,
                                                struct stackable_linux_trampoline_result *out) {
  if (min_patch_len == 0) min_patch_len = 14;
  if (max_scan == 0) max_scan = 64;
  stackable_linux_init_trampoline_result(out, target, (size_t)min_patch_len);
  if (target == NULL) {
    if (out) out->diagnostic = STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
    return STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
  }

  size_t copied = 0;
  long unsupported = -1;
  int rc = stackable_linux_measure_relocatable_prefix(
      target, (size_t)min_patch_len, (size_t)max_scan, &copied, &unsupported);
  if (out) {
    out->diagnostic = rc;
    out->copied_len = (unsigned long)copied;
    out->unsupported_offset = unsupported;
  }
  return rc;
}

int stackable_linux_build_original_trampoline(void *target,
                                              unsigned long min_patch_len,
                                              unsigned long max_scan,
                                              struct stackable_linux_trampoline_result *out) {
  if (min_patch_len == 0) min_patch_len = 14;
  if (max_scan == 0) max_scan = 64;
  stackable_linux_init_trampoline_result(out, target, (size_t)min_patch_len);
  if (target == NULL) {
    if (out) out->diagnostic = STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
    return STACKABLE_LINUX_PATCH_INVALID_ARGUMENT;
  }

  size_t copied = 0;
  long unsupported = -1;
  int rc = stackable_linux_measure_relocatable_prefix(
      target, (size_t)min_patch_len, (size_t)max_scan, &copied, &unsupported);
  if (rc != STACKABLE_LINUX_PATCH_OK) {
    if (out) {
      out->diagnostic = rc;
      out->unsupported_offset = unsupported;
    }
    return rc;
  }

  size_t total = copied + 14;
  long mapped = stackable_linux_raw_mmap(NULL, total, PROT_READ | PROT_WRITE,
                                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (mapped < 0) {
    if (out) {
      out->diagnostic = STACKABLE_LINUX_PATCH_TRAMPOLINE_ALLOC_FAILED;
      out->os_errno = (int)(-mapped);
    }
    return STACKABLE_LINUX_PATCH_TRAMPOLINE_ALLOC_FAILED;
  }

  unsigned char *tramp = (unsigned char *)(uintptr_t)mapped;
  memcpy(tramp, target, copied);
  stackable_linux_write_abs_jump(tramp + copied,
      (void *)((uintptr_t)target + copied));

  long protect_rc = stackable_linux_raw_mprotect((uintptr_t)tramp, total,
                                                 PROT_READ | PROT_EXEC);
  if (protect_rc < 0) {
    if (out) {
      out->diagnostic = STACKABLE_LINUX_PATCH_TRAMPOLINE_BUILD_FAILED;
      out->os_errno = (int)(-protect_rc);
    }
    return STACKABLE_LINUX_PATCH_TRAMPOLINE_BUILD_FAILED;
  }

  if (out) {
    out->diagnostic = STACKABLE_LINUX_PATCH_OK;
    out->entry = (unsigned long)(uintptr_t)tramp;
    out->copied_len = (unsigned long)copied;
  }
  return STACKABLE_LINUX_PATCH_OK;
}
