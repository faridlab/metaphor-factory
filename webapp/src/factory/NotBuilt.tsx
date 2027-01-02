import { IconHammer } from "@tabler/icons-react";
import { Page } from "@/components/page/Page";
import { EmptyState } from "@/components/primitives";
import s from "./factory.module.css";

export function NotBuilt({ title }: { title: string }) {
  return (
    <div className={s.page}>
      <Page title={title}>
        <EmptyState
          icon={IconHammer}
          title="Not built yet"
          body="This page is part of the first release and is not ready."
        />
      </Page>
    </div>
  );
}
