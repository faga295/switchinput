import {
  Animated,
  Easing,
  ShaderTransition,
  View,
  cleanup,
  computed,
  createAnimatedValue,
  effect,
  reduceMotion,
  shadersAvailable,
  signal,
  type AnimatedValue,
  type Bounds,
  type CompositeAnimation,
  type JSX,
  type StyleProp,
  type ViewStyle,
} from "nsh";
import { Button, type ButtonProps } from "nsh-shadcn";
import type { PopoverShadowInset } from "./popover";

export const LIQUID_SPRINGS = {
  hoverX: { stiffness: 289, damping: 14.3, mass: 1 },
  hoverY: { stiffness: 144, damping: 8.2, mass: 1 },
  lensMove: { stiffness: 380, damping: 28, mass: 1 },
  lensSwellX: { stiffness: 340, damping: 22, mass: 1 },
  lensSwellY: { stiffness: 240, damping: 18, mass: 1 },
  pop: { stiffness: 380, damping: 24, mass: 1 },
} as const;

export const LIQUID_TRANSITION_CONFIG = {
  defaultDurationMs: 210,
  scaleDelta: 0.014,
  maxBlurPx: 2.2,
  enterBlurPx: 2.0,
} as const;

export const LIQUID_POPOVER_CURTAIN_CONFIG = {
  unfoldDurationMs: 220,
  opacityDurationMs: 110,
  fromTranslateY: -6,
  fromShadowScaleY: 0.24,
  fromClipBottomPercent: 76,
  borderRadius: 12,
  shadow:
    "0 13px 16px -4px rgba(15, 23, 42, 0.15), 0 4px 6px -2px rgba(15, 23, 42, 0.08)",
} as const;

const CURTAIN_EASING = Easing.bezier(0.19, 1, 0.22, 1);
const CURTAIN_CSS_EASING = "cubic-bezier(0.19, 1, 0.22, 1)";

function scheduleTwoFrames(callback: () => void): () => void {
  if (typeof requestAnimationFrame !== "function") {
    callback();
    return () => {};
  }

  let firstFrame: number | undefined;
  let secondFrame: number | undefined;
  let cancelled = false;

  firstFrame = requestAnimationFrame(() => {
    if (cancelled) return;
    secondFrame = requestAnimationFrame(() => {
      if (cancelled) return;
      callback();
    });
  });

  return () => {
    cancelled = true;
    if (typeof cancelAnimationFrame === "function") {
      if (firstFrame !== undefined) cancelAnimationFrame(firstFrame);
      if (secondFrame !== undefined) cancelAnimationFrame(secondFrame);
    }
  };
}

function wgslFloat(value: number): string {
  return Number.isInteger(value) ? `${value}.0` : `${value}`;
}

export const LIQUID_OPTICAL_TRANSITION_SHADER = `
fn easeOutQuint(value: f32) -> f32 {
  let inv = 1.0 - clamp(value, 0.0, 1.0);
  return 1.0 - inv * inv * inv * inv * inv;
}

fn easeOutCubic(value: f32) -> f32 {
  let inv = 1.0 - clamp(value, 0.0, 1.0);
  return 1.0 - inv * inv * inv;
}

fn premul(color: vec4f) -> vec4f {
  return vec4f(color.rgb * color.a, color.a);
}

fn unpremul(color: vec4f) -> vec4f {
  if (color.a <= 0.0001) {
    return vec4f(0.0, 0.0, 0.0, 0.0);
  }
  return vec4f(
    clamp(color.rgb / color.a, vec3f(0.0), vec3f(1.0)),
    clamp(color.a, 0.0, 1.0),
  );
}

fn sampleFromBlurPremul(uv: vec2f, radiusPx: f32, size: vec2f) -> vec4f {
  let clamped = clamp(uv, vec2f(0.0), vec2f(1.0));
  if (radiusPx < 0.05) {
    return premul(sample_from(clamped));
  }
  let stepUv = vec2f(radiusPx) / size;
  let diagUv = stepUv * 0.70710678;
  var accum = premul(sample_from(clamped)) * 0.25;
  accum += premul(sample_from(clamp(uv + vec2f(stepUv.x, 0.0), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_from(clamp(uv - vec2f(stepUv.x, 0.0), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_from(clamp(uv + vec2f(0.0, stepUv.y), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_from(clamp(uv - vec2f(0.0, stepUv.y), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_from(clamp(uv + vec2f(diagUv.x, diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  accum += premul(sample_from(clamp(uv + vec2f(-diagUv.x, diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  accum += premul(sample_from(clamp(uv + vec2f(diagUv.x, -diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  accum += premul(sample_from(clamp(uv + vec2f(-diagUv.x, -diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  return accum;
}

fn sampleToBlurPremul(uv: vec2f, radiusPx: f32, size: vec2f) -> vec4f {
  let clamped = clamp(uv, vec2f(0.0), vec2f(1.0));
  if (radiusPx < 0.05) {
    return premul(sample_to(clamped));
  }
  let stepUv = vec2f(radiusPx) / size;
  let diagUv = stepUv * 0.70710678;
  var accum = premul(sample_to(clamped)) * 0.25;
  accum += premul(sample_to(clamp(uv + vec2f(stepUv.x, 0.0), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_to(clamp(uv - vec2f(stepUv.x, 0.0), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_to(clamp(uv + vec2f(0.0, stepUv.y), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_to(clamp(uv - vec2f(0.0, stepUv.y), vec2f(0.0), vec2f(1.0)))) * 0.125;
  accum += premul(sample_to(clamp(uv + vec2f(diagUv.x, diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  accum += premul(sample_to(clamp(uv + vec2f(-diagUv.x, diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  accum += premul(sample_to(clamp(uv + vec2f(diagUv.x, -diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  accum += premul(sample_to(clamp(uv + vec2f(-diagUv.x, -diagUv.y), vec2f(0.0), vec2f(1.0)))) * 0.0625;
  return accum;
}

fn shade(uv: vec2f) -> vec4f {
  let progress = clamp(nsh.progress, 0.0, 1.0);
  let size = max(nsh.size, vec2f(1.0));
  let eased = easeOutQuint(progress);
  let bell = sin(progress * 3.14159265);

  let scaleFrom = 1.0 - ${wgslFloat(LIQUID_TRANSITION_CONFIG.scaleDelta)} * eased;
  let uvFrom = (uv - vec2f(0.5)) / scaleFrom + vec2f(0.5);
  let blurFrom = ${wgslFloat(LIQUID_TRANSITION_CONFIG.maxBlurPx)} * bell;

  let scaleTo = ${wgslFloat(1 - LIQUID_TRANSITION_CONFIG.scaleDelta)} + ${wgslFloat(LIQUID_TRANSITION_CONFIG.scaleDelta)} * eased;
  let uvTo = (uv - vec2f(0.5)) / scaleTo + vec2f(0.5);
  let blurTo = ${wgslFloat(LIQUID_TRANSITION_CONFIG.enterBlurPx)} * (1.0 - eased);

  let blendFactor = easeOutCubic(progress);
  let fromPremul = sampleFromBlurPremul(uvFrom, blurFrom, size);
  let toPremul = sampleToBlurPremul(uvTo, blurTo, size);
  return unpremul(mix(fromPremul, toPremul, blendFactor));
}
`;

const BUTTON_TRANSITION_STYLE: ViewStyle = {
  transitionProperty: "transform, background-color, border-color, box-shadow",
  transitionTimingFunction: "spring(256, 16.5)",
};

export interface LiquidHoverPressOptions {
  hoverScale?: number | (() => number | undefined);
}

export function createLiquidHoverPress(options?: LiquidHoverPressOptions) {
  const resolveHoverScale = () => {
    const option = options?.hoverScale;
    const value = typeof option === "function" ? option() : option;
    return value ?? 1.04;
  };
  const scaleX = createAnimatedValue(1);
  const scaleY = createAnimatedValue(1);
  let activeAnimation: CompositeAnimation | null = null;
  let isElevated = false;

  const stopActive = () => {
    activeAnimation?.stop();
    activeAnimation = null;
  };

  const springTo = (target: number) => {
    stopActive();
    activeAnimation = Animated.parallel([
      Animated.spring(scaleX, { toValue: target, ...LIQUID_SPRINGS.hoverX }),
      Animated.spring(scaleY, { toValue: target, ...LIQUID_SPRINGS.hoverY }),
    ]);
    void activeAnimation.start();
  };

  const reset = (immediate: boolean) => {
    const needsReset = isElevated || activeAnimation !== null;
    isElevated = false;
    if (!needsReset) return;
    if (immediate || reduceMotion()) {
      stopActive();
      scaleX.set(1);
      scaleY.set(1);
      return;
    }
    springTo(1);
  };

  const onMouseEnter = () => {
    if (reduceMotion()) {
      reset(true);
      return;
    }
    isElevated = true;
    springTo(resolveHoverScale());
  };

  const onMouseLeave = () => {
    if (!isElevated) return;
    reset(reduceMotion());
  };

  cleanup(stopActive);

  return {
    style: {
      scale: [1, 1],
      transform: [{ scaleX }, { scaleY }],
    } as ViewStyle,
    onMouseEnter,
    onMouseLeave,
    reset,
  };
}

export interface LiquidButtonProps extends ButtonProps {
  hoverScale?: number;
  pressScale?: number;
}

export function LiquidButton(props: LiquidButtonProps) {
  const hoverPress = createLiquidHoverPress({
    hoverScale: () => props.hoverScale,
  });
  const activeScaleStyle = computed<ViewStyle | undefined>(() => {
    if (props.disabled || reduceMotion()) {
      return undefined;
    }
    const pressScale = props.pressScale ?? 1.08;
    const pressScaleY = 1 + (pressScale - 1) * 0.72;
    return { scale: [pressScale, pressScaleY] };
  });

  effect(() => {
    const reduced = reduceMotion();
    if (props.disabled || reduced) {
      hoverPress.reset(reduced);
    }
  });

  return (
    <Button
      testID={props.testID}
      label={props.label}
      variant={props.variant}
      size={props.size}
      icon={props.icon}
      disabled={props.disabled}
      accessibilityLabel={props.accessibilityLabel}
      leading={props.leading}
      class={props.class}
      classList={props.classList}
      tooltip={props.tooltip}
      focusable={props.focusable}
      accessible={props.accessible}
      role={props.role}
      ref={props.ref}
      onLayout={props.onLayout}
      style={
        reduceMotion()
          ? [hoverPress.style, props.style]
          : [BUTTON_TRANSITION_STYLE, hoverPress.style, props.style]
      }
      activeStyle={
        activeScaleStyle()
          ? props.activeStyle
            ? [activeScaleStyle()!, props.activeStyle]
            : activeScaleStyle()
          : props.activeStyle
      }
      onMouseEnter={(event) => {
        if (!props.disabled) hoverPress.onMouseEnter();
        props.onMouseEnter?.(event);
      }}
      onMouseLeave={(event) => {
        hoverPress.onMouseLeave();
        props.onMouseLeave?.(event);
      }}
      onPress={props.onPress}
    >
      {props.children}
    </Button>
  );
}

export interface LiquidPopInProps {
  fromScale?: number;
  fromX?: number;
  fromY?: number;
  style?: StyleProp<ViewStyle>;
  class?: string;
  children?: JSX.Element;
}

export function LiquidPopIn(props: LiquidPopInProps) {
  const shouldReduceMotion = reduceMotion();
  const scale = createAnimatedValue(
    shouldReduceMotion ? 1 : (props.fromScale ?? 0.92),
  );
  const translateX = createAnimatedValue(
    shouldReduceMotion ? 0 : (props.fromX ?? 0),
  );
  const translateY = createAnimatedValue(
    shouldReduceMotion ? 0 : (props.fromY ?? 0),
  );
  const opacity = createAnimatedValue(shouldReduceMotion ? 1 : 0);

  if (!shouldReduceMotion) {
    const entrance = Animated.parallel([
      Animated.spring(scale, { toValue: 1, ...LIQUID_SPRINGS.pop }),
      Animated.spring(translateX, { toValue: 0, ...LIQUID_SPRINGS.pop }),
      Animated.spring(translateY, { toValue: 0, ...LIQUID_SPRINGS.pop }),
      Animated.timing(opacity, {
        toValue: 1,
        duration: 160,
        easing: Easing.out(Easing.quad),
      }),
    ]);
    void entrance.start();
    cleanup(() => entrance.stop());
  }

  return (
    <View
      class={props.class}
      style={[
        {
          opacity,
          transform: [{ translateX }, { translateY }, { scale }],
        },
        props.style,
      ]}
    >
      {props.children}
    </View>
  );
}

export interface LiquidPopoverCurtainProps {
  style?: StyleProp<ViewStyle>;
  children?: JSX.Element;
}

export function LiquidPopoverCurtain(props: LiquidPopoverCurtainProps) {
  const reduced = reduceMotion();
  const opacity = createAnimatedValue(reduced ? 1 : 0);
  const translateY = createAnimatedValue(
    reduced ? 0 : LIQUID_POPOVER_CURTAIN_CONFIG.fromTranslateY,
  );
  const shadowScaleY = createAnimatedValue(
    reduced ? 1 : LIQUID_POPOVER_CURTAIN_CONFIG.fromShadowScaleY,
  );
  const unfolded = signal(reduced);

  if (!reduced) {
    const entrance: CompositeAnimation = Animated.parallel([
      Animated.timing(opacity, {
        toValue: 1,
        duration: LIQUID_POPOVER_CURTAIN_CONFIG.opacityDurationMs,
        easing: Easing.out(Easing.quad),
      }),
      Animated.timing(translateY, {
        toValue: 0,
        duration: LIQUID_POPOVER_CURTAIN_CONFIG.unfoldDurationMs,
        easing: CURTAIN_EASING,
      }),
      Animated.timing(shadowScaleY, {
        toValue: 1,
        duration: LIQUID_POPOVER_CURTAIN_CONFIG.unfoldDurationMs,
        easing: CURTAIN_EASING,
      }),
    ]);
    void entrance.start();
    const cancelFrames = scheduleTwoFrames(() => unfolded.set(true));
    cleanup(() => {
      entrance.stop();
      cancelFrames();
    });
  }

  const radius = LIQUID_POPOVER_CURTAIN_CONFIG.borderRadius;

  return (
    <View
      testID="popover-curtain"
      style={[{ position: "relative", flex: 1 }, props.style]}
    >
      <View
        style={{
          position: "absolute",
          top: 0,
          left: 0,
          right: 0,
          bottom: 0,
          borderRadius: radius,
          borderCurve: "continuous",
          backgroundColor: "#ffffff",
          boxShadow: LIQUID_POPOVER_CURTAIN_CONFIG.shadow,
          pointerEvents: "none",
          transformOrigin: "50% 0%",
          opacity,
          transform: [{ scaleY: shadowScaleY }],
        }}
      />
      <View
        style={{
          flex: 1,
          borderRadius: radius,
          borderCurve: "continuous",
          clipPath: unfolded()
            ? `inset(0px 0px 0px 0px round ${radius}px)`
            : `inset(0px 0px ${LIQUID_POPOVER_CURTAIN_CONFIG.fromClipBottomPercent}% 0px round ${radius}px)`,
          transitionProperty: reduced ? undefined : "clip-path",
          transitionDuration: reduced
            ? undefined
            : LIQUID_POPOVER_CURTAIN_CONFIG.unfoldDurationMs,
          transitionTimingFunction: reduced ? undefined : CURTAIN_CSS_EASING,
        }}
      >
        <View
          style={{
            flex: 1,
            opacity,
            transform: [{ translateY }],
          }}
        >
          {props.children}
        </View>
      </View>
    </View>
  );
}

export interface LiquidPopoverFrameProps {
  inset: PopoverShadowInset;
  onDismiss: () => void;
  children?: JSX.Element;
}

export function LiquidPopoverFrame(props: LiquidPopoverFrameProps) {
  return (
    <View
      testID="popover-frame"
      style={{
        flex: 1,
        position: "relative",
        paddingTop: props.inset.top,
        paddingRight: props.inset.right,
        paddingBottom: props.inset.bottom,
        paddingLeft: props.inset.left,
      }}
    >
      <View
        testID="popover-backdrop"
        focusable={false}
        accessible={false}
        style={{
          position: "absolute",
          top: 0,
          right: 0,
          bottom: 0,
          left: 0,
        }}
        onPress={props.onDismiss}
      />
      <LiquidPopoverCurtain>{props.children}</LiquidPopoverCurtain>
    </View>
  );
}

export function createInputShake() {
  const translateX: AnimatedValue = createAnimatedValue(0);
  let activeShake: CompositeAnimation | null = null;

  const stopShake = () => {
    activeShake?.stop();
    activeShake = null;
  };

  const trigger = () => {
    if (reduceMotion()) return;
    stopShake();
    translateX.set(0);
    activeShake = Animated.keyframes(translateX, {
      keyframes: [0, -4, 4, -3, 3, 0],
      duration: 220,
      easing: Easing.in(Easing.quad),
    });
    void activeShake.start();
  };

  cleanup(stopShake);

  return {
    style: {
      transform: [{ translateX }],
    } as ViewStyle,
    trigger,
  };
}

export interface LiquidTransitionProps {
  value: string | number | boolean;
  duration?: number;
  style?: StyleProp<ViewStyle>;
  class?: string;
  children?: JSX.Element;
}

export function LiquidTransition(props: LiquidTransitionProps) {
  return (
    <ShaderTransition
      value={props.value}
      source={
        shadersAvailable() && !reduceMotion()
          ? LIQUID_OPTICAL_TRANSITION_SHADER
          : undefined
      }
      fallback={reduceMotion() ? "none" : "fade"}
      duration={props.duration ?? LIQUID_TRANSITION_CONFIG.defaultDurationMs}
      style={props.style}
      class={props.class}
    >
      {props.children}
    </ShaderTransition>
  );
}

interface MeasuredRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface LiquidSegmentedItem<T extends string> {
  value: T;
  label: string | (() => string);
  testID?: string;
}

export interface LiquidSegmentedControlProps<T extends string> {
  testID?: string;
  items: readonly LiquidSegmentedItem<T>[];
  value: () => T;
  onSelect: (value: T) => void;
}

export function LiquidSegmentedControl<T extends string>(
  props: LiquidSegmentedControlProps<T>,
) {
  const rects = new Map<T, MeasuredRect>();
  const layoutTick = signal(0);
  const baseWidth = signal(1);
  const baseHeight = signal(1);
  const selectedRect = computed<MeasuredRect | null>(() => {
    void layoutTick();
    return rects.get(props.value()) ?? null;
  });
  const lensReady = computed(() => selectedRect() !== null);

  const lensX = createAnimatedValue(0);
  const lensY = createAnimatedValue(0);
  const lensW = createAnimatedValue(1);
  const lensH = createAnimatedValue(1);
  const swellX = createAnimatedValue(1);
  const swellY = createAnimatedValue(1);

  let hasSnapped = false;
  let lastTargetValue: T | null = null;
  let activeLensAnimation: CompositeAnimation | null = null;
  let activeSwellAnimation: CompositeAnimation | null = null;

  const stopAnimations = () => {
    activeLensAnimation?.stop();
    activeLensAnimation = null;
    activeSwellAnimation?.stop();
    activeSwellAnimation = null;
  };

  const handleItemLayout = (itemValue: T, bounds: Bounds) => {
    if (bounds.size.width <= 0 || bounds.size.height <= 0) return;
    const prev = rects.get(itemValue);
    if (
      prev &&
      Math.abs(prev.x - bounds.origin.x) < 0.25 &&
      Math.abs(prev.y - bounds.origin.y) < 0.25 &&
      Math.abs(prev.width - bounds.size.width) < 0.25 &&
      Math.abs(prev.height - bounds.size.height) < 0.25
    ) {
      return;
    }
    rects.set(itemValue, {
      x: bounds.origin.x,
      y: bounds.origin.y,
      width: bounds.size.width,
      height: bounds.size.height,
    });
    if (baseWidth() <= 1 && baseHeight() <= 1) {
      baseWidth.set(Math.max(bounds.size.width, 1));
      baseHeight.set(Math.max(bounds.size.height, 1));
    }
    layoutTick.update((tick) => tick + 1);
  };

  effect(() => {
    const selected = props.value();
    const rect = selectedRect();
    if (!rect) return;

    if (!hasSnapped || reduceMotion()) {
      stopAnimations();
      lensX.set(rect.x);
      lensY.set(rect.y);
      lensW.set(rect.width);
      lensH.set(rect.height);
      swellX.set(1);
      swellY.set(1);
      hasSnapped = true;
      lastTargetValue = selected;
      return;
    }

    stopAnimations();
    activeLensAnimation = Animated.parallel([
      Animated.spring(lensX, { toValue: rect.x, ...LIQUID_SPRINGS.lensMove }),
      Animated.spring(lensY, { toValue: rect.y, ...LIQUID_SPRINGS.lensMove }),
      Animated.spring(lensW, { toValue: rect.width, ...LIQUID_SPRINGS.lensMove }),
      Animated.spring(lensH, { toValue: rect.height, ...LIQUID_SPRINGS.lensMove }),
    ]);
    void activeLensAnimation.start();

    if (lastTargetValue !== selected) {
      activeSwellAnimation = Animated.parallel([
        Animated.sequence([
          Animated.timing(swellX, {
            toValue: 1.08,
            duration: 90,
            easing: Easing.out(Easing.quad),
          }),
          Animated.spring(swellX, { toValue: 1, ...LIQUID_SPRINGS.lensSwellX }),
        ]),
        Animated.sequence([
          Animated.timing(swellY, {
            toValue: 0.94,
            duration: 90,
            easing: Easing.out(Easing.quad),
          }),
          Animated.spring(swellY, { toValue: 1, ...LIQUID_SPRINGS.lensSwellY }),
        ]),
      ]);
      void activeSwellAnimation.start();
    }

    lastTargetValue = selected;
  });

  cleanup(stopAnimations);

  const lensTranslateX = () =>
    Animated.add(lensX, Animated.multiply(Animated.subtract(lensW, baseWidth()), 0.5));
  const lensTranslateY = () =>
    Animated.add(lensY, Animated.multiply(Animated.subtract(lensH, baseHeight()), 0.5));
  const lensScaleX = () =>
    Animated.multiply(Animated.divide(lensW, baseWidth()), swellX);
  const lensScaleY = () =>
    Animated.multiply(Animated.divide(lensH, baseHeight()), swellY);

  return (
    <View
      testID={props.testID}
      style={{
        position: "relative",
        flexDirection: "row",
        flexWrap: "wrap",
        alignItems: "center",
        padding: 2,
        gap: 2,
        borderRadius: 8,
        borderCurve: "continuous",
        backgroundColor: "#f0f0f2",
        alignSelf: "flex-start",
      }}
    >
      {lensReady() ? (
        <View
          style={{
            position: "absolute",
            left: 0,
            top: 0,
            width: baseWidth(),
            height: baseHeight(),
            pointerEvents: "none",
            transform: [
              { translateX: lensTranslateX() },
              { translateY: lensTranslateY() },
              { scaleX: lensScaleX() },
              { scaleY: lensScaleY() },
            ],
          }}
        >
          <View
            style={{
              flex: 1,
              borderRadius: 6,
              borderCurve: "continuous",
              backgroundColor: "#ffffff",
              borderWidth: 0.5,
              borderColor: "rgba(0, 0, 0, 0.05)",
              boxShadow: "0 1px 2px rgba(0, 0, 0, 0.08)",
            }}
          />
        </View>
      ) : null}
      {props.items.map((item) => {
        const selected = () => props.value() === item.value;
        return (
          <Button
            testID={item.testID}
            variant="ghost"
            size="xs"
            onLayout={(event) => handleItemLayout(item.value, event.bounds)}
            class={
              selected()
                ? lensReady()
                  ? "h-6 px-2 rounded-md bg-transparent text-neutral-900 font-medium hover:bg-transparent cursor-default"
                  : "h-6 px-2 rounded-md bg-white text-neutral-900 font-medium shadow-sm hover:bg-white cursor-default"
                : "h-6 px-2 rounded-md bg-transparent text-neutral-600 hover:bg-white/70 hover:text-neutral-900 cursor-default"
            }
            style={{ cursor: "default" }}
            label={typeof item.label === "function" ? item.label() : item.label}
            onPress={() => props.onSelect(item.value)}
          />
        );
      })}
    </View>
  );
}
