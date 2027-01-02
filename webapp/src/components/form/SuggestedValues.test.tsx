import { MantineProvider, TextInput } from "@mantine/core";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { type ReactNode, useState } from "react";
import { useForm } from "react-hook-form";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ReadOnlyScope } from "@/components/page/ReadOnlyScope";
import { ticketNote } from "@/test/fixtures";
import { SuggestedValues } from "./SuggestedValues";

afterEach(cleanup);

const noun = ticketNote.label?.singular ?? "";
const values = ["Called the sender", "Waiting for a reply"];

const mount = (ui: ReactNode) => render(<MantineProvider env="test">{ui}</MantineProvider>);

const field = () => screen.getByRole("textbox", { name: noun }) as HTMLInputElement;

function Field() {
  const [text, setText] = useState("");
  return (
    <>
      <TextInput label={noun} value={text} onChange={(e) => setText(e.currentTarget.value)} />
      <SuggestedValues values={values} onPick={setText} />
    </>
  );
}

describe("suggestions under a text input", () => {
  it("names the group, fills the input with the one pressed, and still takes typing", () => {
    mount(<Field />);
    expect(screen.getByRole("group", { name: "Suggested" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Waiting for a reply" }));
    expect(field().value).toBe("Waiting for a reply");
    fireEvent.change(field(), { target: { value: "Something else" } });
    expect(field().value).toBe("Something else");
  });

  it("fills a react-hook-form field without submitting the form", () => {
    const submit = vi.fn();
    let read = () => "";
    function Form() {
      const form = useForm({ defaultValues: { body: "" } });
      read = () => form.getValues("body");
      return (
        <form onSubmit={submit}>
          <TextInput label={noun} {...form.register("body")} />
          <SuggestedValues values={values} onPick={(v) => form.setValue("body", v)} />
        </form>
      );
    }
    mount(<Form />);
    fireEvent.click(screen.getByRole("button", { name: "Called the sender" }));
    expect(field().value).toBe("Called the sender");
    expect(read()).toBe("Called the sender");
    expect(submit).not.toHaveBeenCalled();
  });

  it("draws nothing for an empty list, or on a read-only screen", () => {
    mount(
      <>
        <SuggestedValues values={[]} onPick={() => {}} />
        <ReadOnlyScope readOnly message={null}>
          <SuggestedValues values={values} onPick={() => {}} />
        </ReadOnlyScope>
      </>,
    );
    expect(screen.queryByRole("group", { name: "Suggested" })).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
  });
});
