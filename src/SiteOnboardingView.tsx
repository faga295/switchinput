import { Image, Text, View } from "nsh";
import { Button, Card } from "nsh-shadcn";
import { GLOBE_ICON_URI } from "./popover";

export interface SiteOnboardingViewProps {
  syncedSiteCount: number;
  onOpenInstallGuide: () => void;
  onViewSyncedSites: () => void;
}

const ONBOARDING_STEPS = [
  "加载浏览器扩展（Chrome / Edge / Arc / Firefox）",
  "宿主程序已自动注册 Native Messaging 配置",
  "打开任意网站即可在桌面端或扩展弹窗中配置",
];

export function SiteOnboardingView(props: SiteOnboardingViewProps) {
  return (
    <View
      testID="site-onboarding-view"
      style={{
        flex: 1,
        paddingHorizontal: 14,
        paddingBottom: 14,
      }}
    >
      <Card
        class="flex-1 py-0 gap-0 overflow-hidden"
        style={{
          alignItems: "center",
          justifyContent: "center",
          paddingHorizontal: 24,
          paddingVertical: 28,
        }}
      >
        <View
          style={{
            width: "100%",
            maxWidth: 320,
            alignItems: "center",
            gap: 16,
          }}
        >
          <View style={{ alignItems: "center", gap: 10 }}>
            <View
              class="bg-muted border border-border"
              style={{
                width: 44,
                height: 44,
                borderRadius: 12,
                alignItems: "center",
                justifyContent: "center",
              }}
            >
              <Image
                src={GLOBE_ICON_URI}
                style={{ width: 22, height: 22, tintColor: "#171717" }}
              />
            </View>

            <View style={{ alignItems: "center", gap: 6 }}>
              <Text
                class="text-foreground"
                style={{
                  fontSize: 15,
                  fontWeight: "600",
                  textAlign: "center",
                }}
              >
                安装浏览器扩展以按网站切换
              </Text>
              <Text
                class="text-muted-foreground"
                style={{
                  fontSize: 12.5,
                  lineHeight: 18,
                  textAlign: "center",
                }}
              >
                安装后可按网站域名自动切换输入法，并自动读取本机浏览器图标。
              </Text>
            </View>
          </View>

          <View
            class="bg-muted/60 border border-border/80"
            style={{
              width: "100%",
              borderRadius: 10,
              paddingHorizontal: 14,
              paddingVertical: 12,
              gap: 10,
            }}
          >
            {ONBOARDING_STEPS.map((step, index) => (
              <View
                style={{
                  flexDirection: "row",
                  alignItems: "flex-start",
                  gap: 10,
                }}
              >
                <View
                  style={{
                    width: 18,
                    height: 18,
                    borderRadius: 9,
                    backgroundColor: "#171717",
                    alignItems: "center",
                    justifyContent: "center",
                    marginTop: 1,
                    flexShrink: 0,
                  }}
                >
                  <Text
                    style={{
                      fontSize: 10.5,
                      fontWeight: "600",
                      color: "#ffffff",
                      lineHeight: 12,
                    }}
                  >
                    {String(index + 1)}
                  </Text>
                </View>
                <Text
                  class="text-foreground"
                  style={{
                    flex: 1,
                    fontSize: 12,
                    lineHeight: 18,
                  }}
                >
                  {step}
                </Text>
              </View>
            ))}
          </View>

          <View style={{ width: "100%", alignItems: "center", gap: 6 }}>
            <Button
              testID="open-extension-install-btn"
              variant="default"
              size="sm"
              class="w-full h-8 text-xs font-medium cursor-default"
              style={{ width: "100%", cursor: "default" }}
              label="前往安装浏览器扩展"
              onPress={props.onOpenInstallGuide}
            />
            {props.syncedSiteCount > 0 ? (
              <Button
                testID="view-synced-sites-btn"
                variant="ghost"
                size="xs"
                class="h-7 px-2.5 text-xs text-muted-foreground hover:text-foreground cursor-default"
                style={{ cursor: "default" }}
                label={`查看已有云同步网站规则 (${props.syncedSiteCount})`}
                onPress={props.onViewSyncedSites}
              />
            ) : null}
          </View>
        </View>
      </Card>
    </View>
  );
}
