<script lang="ts">
  import { onMount } from 'svelte';

  import { rust } from '@codemirror/lang-rust';
  import { HighlightStyle, bracketMatching, indentOnInput, syntaxHighlighting } from '@codemirror/language';
  import { Compartment, EditorState, StateEffect, StateField } from '@codemirror/state';
  import {
    Decoration,
    EditorView,
    crosshairCursor,
    drawSelection,
    dropCursor,
    highlightActiveLine,
    highlightActiveLineGutter,
    highlightSpecialChars,
    keymap,
    lineNumbers,
    placeholder as placeholderExtension,
    rectangularSelection,
  } from '@codemirror/view';
  import type { DecorationSet } from '@codemirror/view';
  import { tags } from '@lezer/highlight';

  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';

  let {
    value = $bindable(''),
    readonly = $bindable(false),
    filename = null,
    placeholder = '// 在此輸入 Rhai 腳本…',
    diagnostic = null,
    onchange,
    onsave,
  }: {
    /** 目前編輯器內容（支援 `bind:value`）。 */
    value?: string;
    /** 唯讀狀態（支援 `bind:readonly`）。 */
    readonly?: boolean;
    /** 顯示於標題列的檔案名稱。 */
    filename?: string | null;
    /** 內容為空時的提示文字。 */
    placeholder?: string;
    /** 後端回傳的預編譯診斷；設定時標記對應錯誤行並自動捲動。 */
    diagnostic?: { line: number; column?: number; message?: string } | null;
    /** 內容變更時回呼（來源為使用者輸入）。 */
    onchange?: (value: string) => void;
    /** 按下 `Cmd/Ctrl+S` 時回呼，附帶當前完整內容。 */
    onsave?: (value: string) => void;
  } = $props();

  /** 控制唯讀／可編輯狀態的動態設定區間。 */
  const editableCompartment = new Compartment();

  /** 深色語法高亮配色，對齊管理後台整體深色主題。 */
  const highlightStyle = HighlightStyle.define([
    { tag: [tags.keyword, tags.operatorKeyword, tags.modifier], color: '#c792ea' },
    { tag: [tags.string, tags.special(tags.string)], color: '#c3e88d' },
    { tag: [tags.number, tags.integer, tags.float, tags.bool], color: '#f78c6c' },
    { tag: [tags.comment, tags.lineComment, tags.blockComment], color: '#7f8ea3', fontStyle: 'italic' },
    { tag: [tags.function(tags.variableName), tags.function(tags.propertyName)], color: '#82aaff' },
    { tag: [tags.typeName, tags.className, tags.namespace], color: '#ffcb6b' },
    { tag: [tags.propertyName, tags.attributeName], color: '#f07178' },
    { tag: [tags.variableName], color: '#d6deeb' },
    { tag: [tags.operator, tags.punctuation, tags.bracket], color: '#89ddff' },
    { tag: [tags.meta, tags.annotation], color: '#ffcb6b' },
    { tag: tags.invalid, color: '#ff5370' },
    { tag: tags.strong, fontWeight: 'bold' },
    { tag: tags.emphasis, fontStyle: 'italic' },
  ]);

  /** 將 1-based 行號轉為紅色錯誤行裝飾；`null` 代表清除標記。 */
  const setErrorLineEffect = StateEffect.define<number | null>();

  const errorLineField = StateField.define<DecorationSet>({
    create: () => Decoration.none,
    update(decorations, transaction) {
      for (const effect of transaction.effects) {
        if (!effect.is(setErrorLineEffect)) {
          continue;
        }

        const lineNumber = effect.value;
        if (
          lineNumber === null ||
          lineNumber < 1 ||
          lineNumber > transaction.state.doc.lines
        ) {
          return Decoration.none;
        }

        const line = transaction.state.doc.line(lineNumber);
        return Decoration.set([Decoration.line({ class: 'cm-error-line' }).range(line.from)]);
      }

      return decorations.map(transaction.changes);
    },
    provide: (field) => EditorView.decorations.from(field),
  });

  /** 編輯器外觀，沿用 shadcn-admin 語意化色票與等寬字型。 */
  const editorTheme = EditorView.theme(
    {
      '&': {
        height: '100%',
        color: 'var(--foreground)',
        backgroundColor: 'transparent',
        fontSize: '13px',
      },
      '&.cm-focused': { outline: 'none' },
      '.cm-scroller': {
        overflow: 'auto',
        fontFamily:
          'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace',
        lineHeight: '1.65',
      },
      '.cm-content': { padding: '12px 0', caretColor: 'var(--ring)' },
      '.cm-line': { padding: '0 12px' },
      '.cm-gutters': {
        backgroundColor: 'transparent',
        color: 'var(--muted-foreground)',
        border: 'none',
        borderRight: '1px solid var(--border)',
        paddingLeft: '4px',
      },
      '.cm-activeLineGutter': {
        backgroundColor: 'var(--accent)',
        color: 'var(--accent-foreground)',
      },
      '.cm-activeLine': { backgroundColor: 'color-mix(in oklab, var(--accent) 45%, transparent)' },
      '.cm-selectionBackground, ::selection': {
        backgroundColor: 'color-mix(in oklab, var(--ring) 35%, transparent)',
      },
      '&.cm-focused .cm-selectionBackground': {
        backgroundColor: 'color-mix(in oklab, var(--ring) 45%, transparent)',
      },
      '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--foreground)' },
      '.cm-selectionMatch': {
        backgroundColor: 'color-mix(in oklab, var(--primary) 20%, transparent)',
      },
      '.cm-matchingBracket, &.cm-focused .cm-matchingBracket': {
        backgroundColor: 'color-mix(in oklab, var(--ring) 30%, transparent)',
        outline: '1px solid var(--ring)',
      },
      '.cm-error-line': {
        backgroundColor: 'color-mix(in oklab, var(--destructive) 20%, transparent)',
        boxShadow: 'inset 3px 0 0 var(--destructive)',
      },
      '.cm-placeholder': { color: 'var(--muted-foreground)' },
    },
    { dark: true },
  );

  let container = $state<HTMLDivElement | null>(null);
  let view = $state.raw<EditorView | null>(null);
  /** 標記目前是否為外部同步，避免回寫造成父層誤判為使用者編輯。 */
  let applyingExternal = false;

  const lineCount = $derived(value.length === 0 ? 1 : value.split('\n').length);
  const charCount = $derived(value.length);

  function editableExtensions(isReadonly: boolean) {
    return [EditorState.readOnly.of(isReadonly), EditorView.editable.of(!isReadonly)];
  }

  onMount(() => {
    if (container === null) {
      return;
    }

    const editor = new EditorView({
      parent: container,
      state: EditorState.create({
        doc: value,
        extensions: [
          lineNumbers(),
          highlightActiveLineGutter(),
          highlightSpecialChars(),
          drawSelection(),
          dropCursor(),
          rectangularSelection(),
          crosshairCursor(),
          highlightActiveLine(),
          indentOnInput(),
          bracketMatching(),
          EditorState.tabSize.of(2),
          EditorView.lineWrapping,
          placeholderExtension(placeholder),
          rust(),
          syntaxHighlighting(highlightStyle),
          editorTheme,
          errorLineField,
          keymap.of([
            {
              key: 'Mod-s',
              preventDefault: true,
              run: (target) => {
                if (!target.state.readOnly) {
                  onsave?.(target.state.doc.toString());
                }
                return true;
              },
            },
          ]),
          editableCompartment.of(editableExtensions(readonly)),
          EditorView.updateListener.of((update) => {
            if (!update.docChanged || applyingExternal) {
              return;
            }

            const next = update.state.doc.toString();
            value = next;
            onchange?.(next);
          }),
        ],
      }),
    });

    view = editor;

    return () => {
      editor.destroy();
      view = null;
    };
  });

  // 同步唯讀／可編輯狀態。
  $effect(() => {
    const editor = view;
    const isReadonly = readonly;

    if (editor === null) {
      return;
    }

    editor.dispatch({
      effects: editableCompartment.reconfigure(editableExtensions(isReadonly)),
    });
  });

  // 同步父層替換的內容（例如切換腳本），並避免回寫觸發 onchange。
  $effect(() => {
    const editor = view;
    const next = value;

    if (editor === null) {
      return;
    }

    if (editor.state.doc.toString() === next) {
      return;
    }

    applyingExternal = true;
    try {
      editor.dispatch({
        changes: { from: 0, to: editor.state.doc.length, insert: next },
      });
    } finally {
      applyingExternal = false;
    }
  });

  // 同步預編譯診斷：標記錯誤行紅色底色並自動捲動至該行，不更動內容。
  $effect(() => {
    const editor = view;
    const current = diagnostic;

    if (editor === null) {
      return;
    }

    const lineNumber =
      current !== null && Number.isFinite(current.line) && current.line >= 1
        ? Math.floor(current.line)
        : null;

    editor.dispatch({ effects: setErrorLineEffect.of(lineNumber) });

    if (lineNumber === null || lineNumber > editor.state.doc.lines) {
      return;
    }

    const line = editor.state.doc.line(lineNumber);
    editor.dispatch({
      selection: { anchor: line.from },
      effects: EditorView.scrollIntoView(line.from, { y: 'center' }),
    });
    editor.focus();
  });
</script>

<Card class="overflow-hidden">
  <div
    class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-muted/30 px-4 py-2.5"
  >
    <div class="flex min-w-0 items-center gap-2">
      <span
        class="h-2 w-2 rounded-full"
        class:bg-emerald-500={!readonly}
        class:bg-amber-500={readonly}
        aria-hidden="true"
      ></span>
      <span class="truncate font-mono text-xs text-muted-foreground">
        {filename ?? 'untitled.rhai'}
      </span>
      <Badge variant="secondary">Rhai</Badge>
      {#if readonly}
        <Badge variant="outline">唯讀</Badge>
      {/if}
    </div>

    <Button
      variant="ghost"
      size="sm"
      aria-pressed={readonly}
      onclick={() => (readonly = !readonly)}
    >
      {readonly ? '解除鎖定' : '切換唯讀'}
    </Button>
  </div>

  <div
    bind:this={container}
    class="h-[60vh] min-h-[320px] max-h-[640px] overflow-hidden"
    aria-label="Rhai 腳本程式碼編輯器"
  ></div>

  <div
    class="flex flex-wrap items-center justify-between gap-2 border-t border-border bg-muted/20 px-4 py-2 text-xs text-muted-foreground"
  >
    <span class="tabular-nums">{lineCount} 行 · {charCount} 字元</span>
    <span class="flex items-center gap-1.5">
      <kbd class="rounded border border-border bg-muted px-1.5 py-0.5 font-mono text-[10px]">
        ⌘/Ctrl
      </kbd>
      <span aria-hidden="true">+</span>
      <kbd class="rounded border border-border bg-muted px-1.5 py-0.5 font-mono text-[10px]">S</kbd>
      <span>儲存</span>
    </span>
  </div>
</Card>
