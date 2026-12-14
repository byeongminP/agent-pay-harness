import { Harness } from "@/components/Harness";

export const dynamic = "force-dynamic";

export default async function Page({
  searchParams,
}: {
  searchParams: Promise<{ screen?: string }>;
}) {
  const params = await searchParams;
  const screen = params.screen && /^0[1-9]$/.test(params.screen) ? params.screen : "01";
  return <Harness screen={screen} />;
}
