# Live Integration Testing Guide

This guide explains how to run live integration tests for browser automation adapters against real AI chat services.

## Overview

Live integration tests validate that adapter selectors and interactions work against the real websites (ChatGPT, Claude, Gemini, Grok, DeepSeek, Kimi, chat.z.ai). These tests use authenticated browser profiles and interact with the actual services.

**IMPORTANT**: Live tests require manual login and may consume API credits. They are excluded from the default test suite.

## Prerequisites

### 1. Authenticated Browser Profile

Live tests require an authenticated browser profile with active sessions for the services you want to test.

**Default profile location**: `~/.local/share/agent-browser-profiles/default/`

To set up authentication:

1. Create/verify the profile directory exists:

   ```bash
   mkdir -p ~/.local/share/agent-browser-profiles/default/browsers/chromium
   ```

2. Log in to the services manually using a browser with the profile
3. Verify cookies are saved in the profile directory

### 2. Network Access

Ensure you have network access to the AI service websites:

- ChatGPT: <https://chatgpt.com>
- Claude: <https://claude.ai>
- Gemini: <https://gemini.google.com>
- Grok: <https://grok.com>
- DeepSeek: <https://chat.deepseek.com>
- Kimi: <https://kimi.moonshot.cn>
- chat.z.ai: <https://chat.z.ai>

### 3. Test Dependencies

Install test dependencies if not already installed:

```bash
cd electron-app
yarn install
```

## Running Live Tests

### Environment Variables

Live tests are controlled by environment variables:

- `SKIP_LIVE_TESTS` - Set to skip all live tests (default: check if CI environment)
- `RUN_WRITE_TESTS` - Set to `true` to enable write tests (tests that submit prompts)
- `LIVE_TEST_TIMEOUT` - Override default timeout (60000ms)

### Run All Live Tests (Read-Only Mode)

Read-only tests only navigate and read data. They don't submit prompts.

```bash
cd electron-app
yarn test:live
```

### Run Specific Service Tests

```bash
# Test ChatGPT adapter
yarn test src/main/browser-automation/adapters/__tests__/live-chatgpt.test.ts

# Test Claude adapter
yarn test src/main/browser-automation/adapters/__tests__/live-claude.test.ts

# Test Gemini adapter
yarn test src/main/browser-automation/adapters/__tests__/live-gemini.test.ts

# Test Grok adapter
yarn test src/main/browser-automation/adapters/__tests__/live-grok.test.ts

# Test DeepSeek adapter
yarn test src/main/browser-automation/adapters/__tests__/live-deepseek.test.ts

# Test Kimi adapter
yarn test src/main/browser-automation/adapters/__tests__/live-kimi.test.ts

# Test chat.z.ai adapter
yarn test src/main/browser-automation/adapters/__tests__/live-chatzai.test.ts
```

### Run Write Tests (Submit Prompts)

**WARNING**: Write tests submit actual prompts to the AI services and may consume API credits or rate limits.

```bash
# Enable write tests
RUN_WRITE_TESTS=true yarn test src/main/browser-automation/adapters/__tests__/live-chatgpt.test.ts
```

### Skip Live Tests

```bash
# Skip all live tests
SKIP_LIVE_TESTS=true yarn test
```

## Test Structure

Each live test file follows this structure:

### 1. Login State Detection

Tests that verify we can detect whether the user is logged in:

- `detects logged-in state via account indicator`
- `finds user account indicator in UI`

### 2. Chat Interface

Tests for the main chat input and submit button:

- `chat input field is accessible`
- `submit button exists`

### 3. Chat History

Tests for sidebar and chat navigation:

- `sidebar is accessible`
- `can detect existing chats`
- `can load and read messages from existing chat` (READ-ONLY)

### 4. New Chat Creation

Tests for creating new chats:

- `new chat button is accessible`

### 5. Prompt Submission (WRITE TESTS)

Tests that submit prompts to the service:

- `can type in chat input using pressSequentially`
- `submitting prompt triggers response`

### 6. Streaming Detection (WRITE TESTS)

Tests for response streaming:

- `can detect when response is streaming`
- `can detect when response is complete`

### 7. Service-Specific Features

Tests for unique features of each service:

- **ChatGPT**: Model selection, GPTs, Projects
- **Claude**: Extended thinking, Artifacts, Projects, MCP servers
- **Gemini**: Quality modes (Fast/Quality/Creative), Deep Research, Gems
- **Grok**: Think Mode, DeepSearch, Imagine, Model selection
- **DeepSeek**: Reasoning mode (R1), Model selection (V3/R1), Web search
- **Kimi**: Web search, File upload
- **chat.z.ai**: Model selection (multi-provider)

## Anti-Detection Strategy

Live tests use anti-detection strategies to avoid triggering bot detection:

1. **Visible mode**: Tests run with `headless: false` to avoid headless browser fingerprinting
2. **Anti-detection flags**: Browser launched with flags that mimic real user behavior
3. **Proper event simulation**: Uses `pressSequentially` instead of `fill` to trigger JS events
4. **Realistic timing**: Adds delays between actions to simulate human interaction
5. **Authenticated profiles**: Uses real logged-in sessions instead of programmatic auth

The anti-detection configuration is in `live-test-utils.ts`:

```typescript
// Anti-detection browser launch args
const ANTI_DETECTION_ARGS = [
  '--disable-blink-features=AutomationControlled',
  '--disable-features=AutomationControlled',
  '--no-first-run',
  '--disable-infobars',
];
```

None of them weakens Chromium's sandbox: a live run opens a logged-in
profile, so it never passes `--no-sandbox`.

## Troubleshooting

### Tests Skip with "Profile directory doesn't exist"

**Cause**: The browser profile directory is not found

**Solution**:

1. Check the profile path exists: `ls -la ~/.local/share/agent-browser-profiles/default/`
2. Create the directory if missing: `mkdir -p ~/.local/share/agent-browser-profiles/default/browsers/chromium`
3. Verify the path in `live-test-utils.ts` matches your profile location

### Tests Skip with "Not logged in"

**Cause**: The browser profile doesn't have an active session for the service

**Solution**:

1. Open a browser with the profile
2. Navigate to the service website
3. Log in manually
4. Close the browser to save the session
5. Run the tests again

### Tests Fail with Cloudflare CAPTCHA

**Cause**: The service detected automation and shows a CAPTCHA

**Solution**:

1. Verify you're using visible mode (`headless: false`)
2. Check anti-detection flags are enabled
3. Increase hydration wait time in the test
4. Use a real user profile with established session history

### Tests Timeout

**Cause**: Page takes too long to load or respond

**Solution**:

1. Increase timeout: `LIVE_TEST_TIMEOUT=120000 yarn test ...`
2. Check network connectivity
3. Verify the service is not experiencing downtime
4. Increase hydration wait time if the SPA is slow

### Submit Button Stays Disabled

**Cause**: JavaScript event handlers not triggered

**Solution**: Ensure tests use `pressSequentially` instead of `fill` for input:

```typescript
await input.pressSequentially('test message', { delay: 30 });
```

### Selectors Don't Match

**Cause**: The service UI changed

**Solution**:

1. Use the Browser Automation Development Guide to explore the current UI
2. Update the adapter selectors
3. Update the live tests with new selectors
4. Record the changes and dated test results in [Cloud Sessions](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) under LEGACY-M10

## Read-Only vs Write Tests

### Read-Only Tests

- **What they do**: Navigate to pages, read data, verify UI elements exist
- **Safe for**: Regular testing, CI/CD (with auth), frequent runs
- **Examples**: Login detection, sidebar visibility, loading existing chats
- **Run by default**: Yes (when live tests are enabled)

### Write Tests

- **What they do**: Submit prompts, modify service state
- **Caution**: May consume API credits, trigger rate limits, create test data
- **Examples**: Typing in input, submitting prompts, streaming detection
- **Run by default**: No (must set `RUN_WRITE_TESTS=true`)

**Best Practice**: Run read-only tests frequently to catch UI changes. Run write tests sparingly to verify full functionality without excessive API usage.

## Continuous Integration

Live tests can run in CI with these considerations:

1. **Authentication**: An authenticated profile holds live session cookies, so it is a secret. Keep it encrypted, with the key in an environment secret. Restore it only in a job that pull requests from forks cannot start (manual dispatch, or a protected branch with an environment that requires approval). Never put it in `actions/cache` or in an artifact: any workflow run that can restore the cache key or download the artifact can read it.
2. **Rate Limits**: Use separate test accounts with appropriate rate limits
3. **Parallel Execution**: Run each service's tests in parallel jobs
4. **Test Isolation**: Each service test is independent
5. **Failure Handling**: A live test failure doesn't fail CI, because the service's UI may change at any time. It does change the adapter's status. A "Live status" section (☐) in the adapter's `../docs/<Service>.design.md`, kept current unlike the historical text around it, records, for each feature, the date and commit of its last passing live run. A failed live run marks the feature `broken`, with the date, the commit and the failing test, until a later live run passes. An adapter is complete only while none of its features is `broken`. A pass doesn't expire, so a reader judges its age by its date. _Design choice, 2026-12-21._

Example CI configuration:

```yaml
test-live:
  if: github.event_name == 'workflow_dispatch'
  runs-on: ubuntu-latest
  environment: live-tests # holds BROWSER_PROFILE_KEY; requires approval
  strategy:
    matrix:
      service: [chatgpt, claude, gemini, grok, deepseek, kimi, chatzai]
  steps:
    - name: Restore browser profile
      env:
        BROWSER_PROFILE_KEY: ${{ secrets.BROWSER_PROFILE_KEY }}
      run: |
        mkdir -p ~/.local/share/agent-browser-profiles/default
        # The encrypted archive is fetched from the store the environment names.
        age --decrypt -i <(printf '%s' "$BROWSER_PROFILE_KEY") profile.tar.age |
          tar -x -C ~/.local/share/agent-browser-profiles/default

    - name: Run live tests (read-only)
      run: yarn test src/main/browser-automation/adapters/__tests__/live-${{ matrix.service }}.test.ts

    - name: Upload test logs on failure
      if: failure()
      uses: actions/upload-artifact@v3
      with:
        name: live-test-logs-${{ matrix.service }}
        path: test-logs/
```

## Writing New Live Tests

When adding a new service:

1. **Study existing tests**: Use ChatGPT/Claude/Gemini tests as templates
2. **Follow the pattern**: Keep the same test structure and organization
3. **Use anti-detection**: Copy browser setup from `live-test-utils.ts`
4. **Document selectors**: Add detailed comments explaining what each selector targets
5. **Handle edge cases**: Test with no chats, empty input, etc.
6. **Test incrementally**: Start with login detection, then add more tests
7. **Update this guide**: Add service-specific notes if needed

## Service-Specific Notes

### DeepSeek

- **URL**: <https://chat.deepseek.com>
- **Models**: DeepSeek V3, DeepSeek Reasoner (R1)
- **Special features**: Reasoning mode for extended thinking, Web search
- **Input**: Contenteditable div
- **Login**: Account avatar/menu

### Kimi (Moonshot AI)

- **URL**: <https://kimi.moonshot.cn>
- **Language**: Chinese (UI may use Chinese text)
- **Special features**: 200K context window, Web search, File upload
- **Input**: Contenteditable div
- **Login**: Account avatar/menu (may show Chinese text)
- **Notes**: Include both English and Chinese selectors

### chat.z.ai

- **URL**: <https://chat.z.ai>
- **Type**: Multi-model aggregator
- **Special features**: Access to multiple AI models from different providers
- **Input**: Contenteditable div (likely)
- **Login**: Account avatar/menu
- **Notes**: UI pattern may differ from single-provider services

## Performance Tips

1. **Use `test.setTimeout()`**: Set appropriate timeouts for slow operations
2. **Parallel tests**: Run multiple service tests in parallel (they're independent)
3. **Shared context**: Reuse browser context when testing same service
4. **Minimize writes**: Keep write tests minimal to avoid rate limits
5. **Cache profiles**: Store authenticated profiles to avoid manual login

## Security Considerations

1. **Credentials**: Never commit credentials or auth tokens
2. **Profile data**: Don't commit browser profile directories
3. **Test accounts**: Use dedicated test accounts, not personal accounts
4. **Rate limits**: Respect service rate limits to avoid account suspension
5. **Cleanup**: Don't leave test data/chats in production accounts

## Related Documentation

- [Browser Automation Development Guide](../../../../../../docs/Browser-Automation-Development-Guide.md) - Interactive UI exploration workflow
- [ChatServiceAdapter.design.md](../docs/ChatServiceAdapter.design.md) - Historical adapter design. See [Cloud Sessions](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) (LEGACY-M10) for current work.
- [Historical service designs and evidence](../../../../../../docs/archive/milestone-status/adapters.md)

## Support

If you encounter issues:

1. Check the troubleshooting section above
2. Review the Browser Automation Development Guide
3. Check LEGACY-M10 and the linked service evidence for known issues
4. Explore the UI manually using Playwright MCP
5. Update selectors if the service UI changed
