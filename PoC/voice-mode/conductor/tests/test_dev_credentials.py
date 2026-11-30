# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""dev_credentials.py against real files in a temporary directory (no doubles):
the set directory's resolution order and the refusals of policies/dev-credentials.md."""

import pytest

from dev_credentials import CredentialError, credentials_dir, read_secret


def test_the_variable_names_the_directory_else_the_standard_location(tmp_path):
    assert credentials_dir(env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": str(tmp_path)}) == tmp_path
    assert credentials_dir(env={"XDG_CONFIG_HOME": "/x"}).as_posix() == \
        "/x/metacraft/dev-credentials/agent-harbor-voice"
    assert credentials_dir(env={"HOME": "/home/u"}).as_posix() == \
        "/home/u/.config/metacraft/dev-credentials/agent-harbor-voice"
    assert credentials_dir(env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": "", "HOME": "/h"}).as_posix() == \
        "/h/.config/metacraft/dev-credentials/agent-harbor-voice"


def test_a_private_file_is_read_stripped(tmp_path):
    f = tmp_path / "call-engine-token"
    f.write_text("  s3cret-value\n")
    f.chmod(0o600)
    assert read_secret("call-engine-token", env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": str(tmp_path)}) == \
        "s3cret-value"


@pytest.mark.parametrize("setup, says", [
    (lambda f: None, "missing"),
    (lambda f: (f.write_text("v"), f.chmod(0o644)), "readable by group or others"),
    (lambda f: (f.write_text("v"), f.chmod(0o640)), "readable by group or others"),
    (lambda f: (f.write_text(" \n"), f.chmod(0o600)), "empty"),
    (lambda f: f.mkdir(), "not a regular file"),
])
def test_an_unsafe_or_missing_secret_is_refused_without_its_value(tmp_path, setup, says):
    f = tmp_path / "key"
    setup(f)
    with pytest.raises(CredentialError) as e:
        read_secret("key", env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": str(tmp_path)})
    assert says in str(e.value) and str(f) in str(e.value)
    assert "v\n" not in str(e.value)


@pytest.mark.parametrize("name", ["", "../key", ".hidden", "a/b"])
def test_a_name_outside_the_set_is_refused(name):
    with pytest.raises(ValueError):
        read_secret(name, env={"AGENT_HARBOR_VOICE_CREDENTIALS_DIR": "/nonexistent"})
