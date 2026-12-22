import { createContext, useContext, createSignal, For, onCleanup, Show } from "solid-js";
import type { JSX } from "@solidjs/web";
import { DropdownMenu, Icon, Theme, ValueDisplay, type ThemePreset } from "@wfe/components";
import { themePresets } from "@wfe/components/theme";
import { iconCircleUser } from "@wfe/components/icons";

const labels: Record<ThemePreset, string> = {
  default: "Sketchy",
  vanilla: "Vanilla",
  "vanilla-alt": "Vanilla Alt",
  laser: "Laser",
  clean: "Clean",
  "clean-alt": "Clean Alt",
  "clean-ui": "Clean UI",
};
const schemes = ["system", "light", "dark"] as const;

function preference<T extends string>(key: string, choices: readonly T[], fallback: T) {
  const [value, setValue] = createSignal<T>(() => {
    try {
      const saved = localStorage.getItem(key);
      return choices.find((choice) => choice === saved) ?? fallback;
    } catch {
      return fallback;
    }
  });
  function change(next: string) {
    const choice = choices.find((item) => item === next);
    if (!choice) return;
    setValue(() => choice);
    try {
      localStorage.setItem(key, choice);
    } catch {
      // Keep the current choice when storage is blocked.
    }
  }
  return { value, change, choices };
}

const Settings = createContext<{
  preset: ReturnType<typeof preference<ThemePreset>>;
  scheme: ReturnType<typeof preference<(typeof schemes)[number]>>;
}>();

export function Appearance(props: { children: JSX.Element }) {
  const preset = preference("platform.preset", themePresets, "clean-alt");
  const scheme = preference("platform.scheme", schemes, "system");
  const media = window.matchMedia?.("(prefers-color-scheme: dark)");
  const [dark, setDark] = createSignal(media?.matches);
  const update = () => setDark(media.matches);
  media?.addEventListener("change", update);
  onCleanup(() => media?.removeEventListener("change", update));
  const mode = () => {
    const choice = scheme.value();
    return choice === "system" ? (dark() ? "dark" : "light") : choice;
  };
  return (
    <Settings value={{ preset, scheme }}>
      <Theme preset={preset.value()} mode={mode()}>
        {props.children}
      </Theme>
    </Settings>
  );
}

export function AccountMenu(props: { compact: boolean; user: string; signOut: () => Promise<void> }) {
  const { preset, scheme } = useContext(Settings)!;
  return (
    <DropdownMenu placement="bottom-start">
      <DropdownMenu.Trigger aria-label="User menu" kind={props.compact ? "icon" : "embedded"} variant="ghost">
        <Show when={!props.compact} fallback={<Icon glyph={iconCircleUser} />}>
          <ValueDisplay value={props.user} format="short-hash" />
          <DropdownMenu.Icon />
        </Show>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content>
          <DropdownMenu.Group>
            <DropdownMenu.GroupLabel>
              <ValueDisplay value={props.user} format="short-hash" />
            </DropdownMenu.GroupLabel>
          </DropdownMenu.Group>
          <DropdownMenu.Sub>
            <DropdownMenu.SubTrigger>Appearance</DropdownMenu.SubTrigger>
            <DropdownMenu.Portal>
              <DropdownMenu.SubContent>
                <DropdownMenu.RadioGroup value={preset.value()} onChange={preset.change}>
                  <DropdownMenu.GroupLabel>Theme</DropdownMenu.GroupLabel>
                  <For each={preset.choices}>{(choice) => <Choice value={choice} label={labels[choice]} />}</For>
                </DropdownMenu.RadioGroup>
                <DropdownMenu.RadioGroup value={scheme.value()} onChange={scheme.change}>
                  <DropdownMenu.GroupLabel>Mode</DropdownMenu.GroupLabel>
                  <For each={scheme.choices}>
                    {(choice) => <Choice value={choice} label={choice[0]!.toUpperCase() + choice.slice(1)} />}
                  </For>
                </DropdownMenu.RadioGroup>
              </DropdownMenu.SubContent>
            </DropdownMenu.Portal>
          </DropdownMenu.Sub>
          <DropdownMenu.Item onSelect={() => void props.signOut()}>Sign out</DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu>
  );
}

function Choice(props: { value: string; label: string }) {
  return (
    <DropdownMenu.RadioItem value={props.value} closeOnSelect>
      <DropdownMenu.ItemLabel>{props.label}</DropdownMenu.ItemLabel>
      <DropdownMenu.ItemIndicator>
        <Icon name="check" />
      </DropdownMenu.ItemIndicator>
    </DropdownMenu.RadioItem>
  );
}
