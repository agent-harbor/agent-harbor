# Chat Export DOM Investigation Guide

This guide documents the patterns to look for when investigating new chat services for the chat export functionality.

## Investigation Workflow

1. **Navigate to service** using Playwright MCP
2. **Take accessibility snapshot** to see the DOM structure
3. **Identify selectors** for each component (documented below)
4. **Test extraction** with sample chats
5. **Document findings** in the service adapter documentation
6. **Implement extraction function** in `download-chats.ts`
7. **Test with --limit 1 --debug** to verify

## Common Patterns from Existing Services

### Pattern 1: Custom Elements (Gemini)

**Service**: Gemini
**Pattern**: Uses custom web components for messages

```typescript
// User messages
const userQueries = document.querySelectorAll('user-query');

// Assistant messages
const modelResponses = document.querySelectorAll('model-response');

// Extract content
const content = Array.from(element.querySelectorAll('p'))
  .map(p => p.textContent?.trim())
  .filter(Boolean)
  .join('\n\n');
```

**Key discovery**: Custom element names are obvious and semantic. Look for:

- `<user-query>`, `<user-message>`, `<human-message>`
- `<model-response>`, `<ai-response>`, `<assistant-message>`

### Pattern 2: Button Proximity Detection (Grok)

**Service**: Grok
**Pattern**: Messages identified by nearby action buttons

```typescript
// Find indicator buttons
const editButtons = document.querySelectorAll('button[aria-label="Edit"]');
const likeButtons = document.querySelectorAll('button[aria-label="Like"]');

// Traverse up DOM to find message container
let container = button.parentElement;
while (container && attempts < 10) {
  const paragraphs = container.querySelectorAll('p');
  const validPs = Array.from(paragraphs).filter(p => !p.closest('button'));
  if (validPs.length > 0) {
    // Found message container
    break;
  }
  container = container.parentElement;
  attempts++;
}
```

**Key discovery**: Action buttons are consistent. Look for:

- **User messages**: Edit, Regenerate, Delete buttons
- **Assistant messages**: Copy, Like/Dislike, Share buttons

### Pattern 3: Data Attributes (ChatGPT)

**Service**: ChatGPT
**Pattern**: Uses data attributes to mark message roles

```typescript
const userMessages = document.querySelectorAll('[data-message-author-role="user"]');
const assistantMessages = document.querySelectorAll('[data-message-author-role="assistant"]');
```

**Key discovery**: Data attributes provide semantic meaning. Look for:

- `data-role="user"` / `data-role="assistant"`
- `data-message-author-role`
- `data-message-type`
- `data-author`

### Pattern 4: ARIA Roles (Claude)

**Service**: Claude
**Pattern**: Uses articles with headings for message structure

```typescript
// User messages have Edit button in same article
const userArticles = document.querySelectorAll('article:has(button:has-text("Edit"))');

// Assistant messages have feedback buttons
const assistantArticles = document.querySelectorAll(
  'article:has(button:has-text("Give positive feedback"))',
);
```

**Key discovery**: Semantic HTML with ARIA. Look for:

- `<article>` elements for messages
- Headings indicating role ("You said:", "Assistant said:")
- Button proximity within article

## What to Look For (Checklist)

When investigating a new service, systematically check for:

### 1. Chat List / Navigation

- [ ] **Sidebar element**: `nav`, `aside`, `[role="navigation"]`
- [ ] **Chat links**: `a[href*="/chat/"]`, `a[href*="/c/"]`
- [ ] **Chat URL pattern**: Extract from href (e.g., `/chat/{id}`, `/c/{id}`)
- [ ] **Infinite scroll**: Does sidebar have scrollable container?
- [ ] **Command menu**: Any "See all" or "View all chats" dialogs?
- [ ] **Chat title selector**: How to extract chat title?

### 2. Message Structure

- [ ] **Message containers**: `article`, `div[class*="message"]`, custom elements
- [ ] **User message indicator**: Data attribute, button, class name, custom element
- [ ] **Assistant message indicator**: Data attribute, button, class name, custom element
- [ ] **Message content**: `p` tags, `div`, `pre` for code, etc.
- [ ] **Message ordering**: Top-to-bottom or bottom-to-top?

### 3. Button Patterns

- [ ] **User message buttons**: Edit, Regenerate, Delete
- [ ] **Assistant message buttons**: Copy, Like, Dislike, Share, Good/Bad response
- [ ] **Button aria-labels**: What are the exact labels?
- [ ] **Button proximity**: How far from button to message container?

### 4. Content Extraction

- [ ] **Paragraph structure**: Single `<p>` or multiple?
- [ ] **Code blocks**: `<pre>`, `<code>`, special formatting?
- [ ] **Lists**: `<ul>`, `<ol>`, or plain text?
- [ ] **Markdown preservation**: Is markdown visible in DOM or pre-rendered?
- [ ] **Button text cleanup**: What UI text needs to be filtered out?

### 5. Special Considerations

- [ ] **Loading states**: Skeleton screens, loading indicators?
- [ ] **Streaming indicators**: "Generating...", stop button?
- [ ] **Error states**: Failed messages, rate limits?
- [ ] **Multi-modal content**: Images, files, attachments?
- [ ] **Language handling**: Chinese characters, RTL text?

## Investigation Commands (Playwright MCP)

### Navigate to Service

```
mcp__playwright__browser_navigate(url="https://chat.deepseek.com")
```

### Take Snapshot

```
mcp__playwright__browser_snapshot()
```

### Take Screenshot

```
mcp__playwright__browser_take_screenshot(filename="deepseek-chat.png")
```

### Click Element

```
mcp__playwright__browser_click(
  element="See all chats button",
  ref="e123"
)
```

### Evaluate JavaScript

```
mcp__playwright__browser_evaluate(
  function=`
    (() => {
      // Find all buttons
      const buttons = document.querySelectorAll('button');
      return Array.from(buttons)
        .map(b => ({ text: b.textContent?.trim(), aria: b.getAttribute('aria-label') }))
        .slice(0, 20);
    })()
  `
)
```

## Example Investigation Session

### Step 1: Navigate and Login

```
mcp__playwright__browser_navigate(url="https://chat.deepseek.com")
```

Wait for page to load, verify logged in (look for user profile/email).

### Step 2: Take Initial Snapshot

```
mcp__playwright__browser_snapshot()
```

Review the accessibility tree to find:

- Navigation elements
- Chat list links
- Current chat messages (if any)

### Step 3: Navigate to a Chat

Click on a chat link to load messages:

```
mcp__playwright__browser_click(element="Chat link", ref="eXXX")
```

### Step 4: Inspect Message Structure

```
mcp__playwright__browser_snapshot()
```

Look for:

- Articles or divs containing messages
- Buttons near messages
- Data attributes on message containers

### Step 5: Extract Sample Messages

```
mcp__playwright__browser_evaluate(
  function=`
    (() => {
      const messages = [];

      // Try data attributes first
      const dataMessages = document.querySelectorAll('[data-role]');
      if (dataMessages.length > 0) {
        messages.push('Found data-role attributes');
      }

      // Try custom elements
      const customUser = document.querySelectorAll('user-message, user-query');
      const customAssistant = document.querySelectorAll('assistant-message, model-response');
      if (customUser.length > 0 || customAssistant.length > 0) {
        messages.push('Found custom elements');
      }

      // Try button proximity
      const editButtons = document.querySelectorAll('button[aria-label*="Edit"]');
      const copyButtons = document.querySelectorAll('button[aria-label*="Copy"]');
      messages.push(\`Found \${editButtons.length} edit buttons, \${copyButtons.length} copy buttons\`);

      // Try articles
      const articles = document.querySelectorAll('article, [role="article"]');
      messages.push(\`Found \${articles.length} articles\`);

      return messages;
    })()
  `
)
```

### Step 6: Test Extraction Pattern

Based on findings, test the extraction logic:

```javascript
// Example: If using button proximity
const messages = [];
const editButtons = document.querySelectorAll('button[aria-label="Edit"]');
editButtons.forEach(btn => {
  let container = btn.parentElement;
  while (container) {
    const paragraphs = container.querySelectorAll('p');
    if (paragraphs.length > 0) {
      const text = Array.from(paragraphs)
        .map(p => p.textContent)
        .join('\n');
      messages.push({ role: 'user', content: text });
      break;
    }
    container = container.parentElement;
  }
});
```

### Step 7: Document Findings

Record these findings in the service adapter documentation.

- Discovered selectors
- Extraction pattern
- Sample HTML snippets
- Known limitations

## Quick Reference: Selector Patterns

| Pattern          | Example                                   | Services |
| ---------------- | ----------------------------------------- | -------- |
| Custom elements  | `user-query`, `model-response`            | Gemini   |
| Data attributes  | `[data-message-author-role="user"]`       | ChatGPT  |
| Button proximity | `button[aria-label="Edit"]` → traverse up | Grok     |
| ARIA articles    | `article:has(button:has-text("Edit"))`    | Claude   |
| Class names      | `.user-message`, `.assistant-message`     | Common   |

## Tips

1. **Start with the obvious**: Check for data attributes and custom elements first
2. **Look at multiple chats**: Patterns may vary between new vs old chats
3. **Test with long messages**: Ensure multi-paragraph extraction works
4. **Check for lazy loading**: Scroll to load all messages before extracting
5. **Verify order**: Ensure messages maintain chronological order
6. **Handle empty states**: What if chat has no messages?
7. **Test special content**: Code blocks, lists, tables, images

## Troubleshooting

### Messages Not Found

- Check if using shadow DOM (inspect with browser DevTools)
- Verify page fully loaded (wait for network idle)
- Check if messages are in an iframe
- Look for dynamic class names (hashed/obfuscated)

### Incorrect Message Order

- Messages may be bottom-to-top in DOM
- May need to reverse array after extraction
- Check message timestamps if available

### Missing Content

- Content may be in shadow DOM
- May need to query deeper (nested divs)
- Button text may be polluting content
- Hidden elements may need filtering

### Login Issues

- Verify using correct browser profile
- Check for Cloudflare protection
- May need visible browser mode
- Check for session expiration
