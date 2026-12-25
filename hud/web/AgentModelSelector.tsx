import { Check, Search } from 'lucide-react';
import { useMemo, useState } from 'react';

export interface AgentModelSelectorOption {
  value: string;
  label: string;
  provider?: string;
}

export interface AgentModelSelectorProps {
  models: readonly AgentModelSelectorOption[];
  value: string;
  onChange: (value: string) => void | Promise<void>;
  label?: string;
  emptyLabel?: string;
  compact?: boolean;
  disabled?: boolean;
}

const tr = (key: string, fallback: string): string =>
  typeof window !== 'undefined' && typeof window.t === 'function' ? window.t(key) : fallback;

/** Reusable controlled model selector for DCC Buddy Agent surfaces. */
export function AgentModelSelector({
  models,
  value,
  onChange,
  label = tr('ui.models.label', 'Model'),
  emptyLabel = tr('ui.models.empty', 'No models available'),
  compact = false,
  disabled = false,
}: AgentModelSelectorProps) {
  const [query, setQuery] = useState('');
  const filtered = useMemo(() => {
    const clean = query.trim().toLocaleLowerCase();
    if (!clean) return models;
    return models.filter((model) => `${model.label} ${model.value} ${model.provider ?? ''}`.toLocaleLowerCase().includes(clean));
  }, [models, query]);

  return (
    <section className="space-y-2" data-testid="agent-model-selector">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[11.5px] font-semibold text-[var(--dcc-secondary)]">{label}</span>
        <span className="font-mono-tabular text-[10px] text-[var(--dcc-muted)]">{models.length}</span>
      </div>
      <div className="relative">
        <Search size={12} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--dcc-muted)]" />
        <input
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder={tr('ui.models.search_placeholder', 'Search models…')}
          aria-label={tr('ui.models.search_aria', 'Search models')}
          className="h-[30px] w-full rounded-[8px] border border-[var(--dcc-card-border)] bg-[var(--dcc-canvas)] pl-7 pr-2.5 text-[11.5px] text-[var(--dcc-text)] outline-none focus:border-[var(--dcc-border-strong)]"
        />
      </div>
      <div className={`dcc-scroll-thin space-y-0.5 overflow-y-auto rounded-[10px] border border-[var(--dcc-card-border)] bg-[var(--dcc-canvas)] p-1 ${compact ? 'max-h-[128px]' : 'max-h-[196px]'}`}>
        {filtered.length === 0 ? <div className="px-2.5 py-4 text-center text-[11px] text-[var(--dcc-muted)]">{emptyLabel}</div> : filtered.map((model) => {
          const selected = model.value === value;
          return (
            <button
              key={model.value}
              type="button"
              disabled={disabled}
              data-testid={`agent-model-option-${model.value}`}
              aria-pressed={selected}
              onClick={() => void onChange(model.value)}
              className={`flex min-h-[36px] w-full items-center justify-between gap-2 rounded-[8px] px-2.5 py-1.5 text-left text-[11.5px] transition-colors disabled:cursor-not-allowed disabled:opacity-50 ${selected ? 'bg-[var(--dcc-active)] font-medium text-[var(--dcc-text)]' : 'text-[var(--dcc-secondary)] hover:bg-[var(--dcc-hover)] hover:text-[var(--dcc-text)]'}`}
            >
              <span className="min-w-0 flex-1 truncate">{model.label || model.value}</span>
              {model.provider && <span className="shrink-0 font-mono-tabular text-[9.5px] text-[var(--dcc-muted)]">{model.provider}</span>}
              {selected && <Check size={13} className="shrink-0 text-[var(--dcc-text)]" />}
            </button>
          );
        })}
      </div>
    </section>
  );
}
