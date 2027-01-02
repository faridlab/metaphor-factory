import { IconHammer } from "@tabler/icons-react";
import { Page } from "@/components/page/Page";
import { EmptyState } from "@/components/primitives";

export function NotBuilt({ title }: { title: string }) {
  return (
    <Page title={title}>
      <EmptyState
        icon={IconHammer}
        title="Not built yet"
        body="This page is part of the first release and is not ready."
      />
    </Page>
  );
}
