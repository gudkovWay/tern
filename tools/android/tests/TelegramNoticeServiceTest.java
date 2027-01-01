package so.stencil.platform;

import android.app.Notification;
import android.app.PendingIntent;
import android.content.Context;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * Focused host-JVM unit tests for TelegramNoticeService G2 HUD features:
 * - Strict Ozon / Yandex Go delivery-only filtering (20+ Russian & English cases)
 * - MessagingStyle message list normalization & 8-message truncation
 * - Full noticesJson() schema, newest-first sorting, and MAX_NOTICES = 24 eviction
 * - Floating delivery mirror (tern_g2_delivery) post & auto-cancel on removal
 * - Fail-closed replyToNotice / openDraft and self-package feedback-loop prevention
 */
public final class TelegramNoticeServiceTest {
    private static void require(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    private static void deliveryFilterRussianAndEnglish() {
        // --- MUST REJECT (promos, marketing, cashback, ads, generic non-delivery) ---
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Скидка 50% на доставку", "Только сегодня"),
                "reject: Скидка 50% на доставку");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Ozon: −30% на товары дня", "Успейте купить"),
                "reject: Ozon −30% на товары дня");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Акция на быструю доставку", "Выгодная цена от 0₽"),
                "reject: Акция на доставку");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Кэшбэк 15% за заказ", "Оплатите Ozon Картой"),
                "reject: Кэшбэк за заказ");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Кэшбек и баллы за первый заказ", "Дарим 500 баллов"),
                "reject: Кэшбек/баллы/дарим");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Снизили цены в вашей подборке", "Распродажа недели"),
                "reject: Снизили цены / подборка / распродажа");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Розыгрыш призов", "Сделайте заказ до пятницы"),
                "reject: Розыгрыш");
        require(!TelegramNoticeService.isDeliveryNotification(
                "yandex", "default", "Промокод на первый заказ в Лавке", "Скидка 300₽"),
                "reject: Промокод на заказ в Лавке");
        require(!TelegramNoticeService.isDeliveryNotification(
                "yandex", "default", "Выгодная доставка продуктов", "Бонусы Плюса"),
                "reject: Выгодная доставка / бонусы");
        require(!TelegramNoticeService.isDeliveryNotification(
                "yandex", "promo_push", "Курьер приедет за 15 мин", "Скидка 20%"),
                "reject: promo channel always hard-rejected");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "marketing_ads", "Заказ #1001 в пути", "Курьер рядом"),
                "reject: marketing/ads channel always hard-rejected");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "ozon_digest_news", "Ваш заказ", "Рекомендации"),
                "reject: digest/news channel always hard-rejected");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Special offer on your order", "Big summer sale"),
                "reject: English offer/sale on order");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "default", "Рекомендуем посмотреть", "Новая подборка"),
                "reject: no delivery signal");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ozon", "", "", ""),
                "reject: empty notification");
        require(!TelegramNoticeService.isDeliveryNotification(
                "ayugram", "messages", "Курьер уже рядом", "Заказ #4819"),
                "reject: non-delivery app");

        // --- MUST ACCEPT (live courier, delivery, pickup, taxi arrival) ---
        require(TelegramNoticeService.isDeliveryNotification(
                "ozon", "orders", "Курьер уже рядом, заказ #4819", "Будет через 5 минут"),
                "accept: Курьер уже рядом");
        require(TelegramNoticeService.isDeliveryNotification(
                "ozon", "orders", "Ваш заказ передан курьеру, приедет через 15 мин", ""),
                "accept: Заказ передан курьеру");
        require(TelegramNoticeService.isDeliveryNotification(
                "ozon", "orders", "Заказ #4819 прибыл в ПВЗ", "Пункт выдачи на Ленина 10"),
                "accept: ПВЗ / пункт выдачи");
        require(TelegramNoticeService.isDeliveryNotification(
                "ozon", "orders", "Заказ выдан", "Спасибо за получение заказа"),
                "accept: Заказ выдан");
        require(TelegramNoticeService.isDeliveryNotification(
                "ozon", "orders", "Заказ #4819 в пути", "Бонусы будут начислены после получения"),
                "accept: live tracking 'в пути' overrides bonus mention");
        require(TelegramNoticeService.isDeliveryNotification(
                "yandex", "taxi_ride", "Водитель ожидает", "Белый Kia Rio у подъезда"),
                "accept: Водитель ожидает у подъезда");
        require(TelegramNoticeService.isDeliveryNotification(
                "yandex", "taxi_ride", "Подача машины через 2 мин", "Водитель в пути"),
                "accept: Подача машины");
        require(TelegramNoticeService.isDeliveryNotification(
                "yandex", "lavka_orders", "Курьер Лавки у двери", "Заказ #991"),
                "accept: Курьер Лавки у двери");
        require(TelegramNoticeService.isDeliveryNotification(
                "yandex", "delivery", "Courier is arriving", "Order #55 is at your door"),
                "accept: English courier arriving");
        require(TelegramNoticeService.isDeliveryNotification(
                "ozon", "delivery_roads", "Your delivery is ready for pickup", "Pickup point #7"),
                "accept: 'roads' does not trigger 'ads' false positive");
        require(TelegramNoticeService.isDeliveryNotification(
                "yandex", "delivery", "Driver arriving in 3 min", "Silver Hyundai"),
                "accept: English driver arriving");
    }

    private static void messagingStyleAndJsonSchema() {
        TelegramNoticeService.setActive(true);
        TelegramNoticeService.clear();

        // Fallback when rawMessages is null/empty
        List<TelegramNoticeService.NoticeMessage> fallback =
                TelegramNoticeService.normalizeMessages(null, "Мама", "Купи молока", 1000L);
        require(fallback.size() == 1
                && "Мама".equals(fallback.get(0).sender)
                && "Купи молока".equals(fallback.get(0).text)
                && fallback.get(0).timeMs == 1000L,
                "fallback single message");

        // Blank entries skipped, empty sender inherits fallback, >8 trimmed to 8 newest
        List<TelegramNoticeService.NoticeMessage> raw =
                new ArrayList<TelegramNoticeService.NoticeMessage>();
        raw.add(new TelegramNoticeService.NoticeMessage("   ", "\n", 1L));
        for (int i = 1; i <= 11; i++) {
            raw.add(new TelegramNoticeService.NoticeMessage(
                    i == 11 ? "" : "User" + i, "Line " + i, 2000L + i));
        }
        List<TelegramNoticeService.NoticeMessage> norm =
                TelegramNoticeService.normalizeMessages(raw, "Fallback", "Preview", 2099L);
        require(norm.size() == TelegramNoticeService.MAX_MESSAGES,
                "trimmed to MAX_MESSAGES=8, got " + norm.size());
        require("Line 4".equals(norm.get(0).text), "oldest kept is Line 4");
        require("Line 11".equals(norm.get(7).text) && "Fallback".equals(norm.get(7).sender),
                "newest kept is Line 11 with fallback sender");

        // Multi-app noticesJson() schema & newest-first sorting
        require(TelegramNoticeService.recordNotice(
                "k-old", "ayugram", "Алекс", "Алекс", "Привет", 1000L,
                Arrays.asList(
                        new TelegramNoticeService.NoticeMessage("Алекс", "Как дела?", 900L),
                        new TelegramNoticeService.NoticeMessage("Алекс", "Привет", 1000L)),
                true),
                "record older ayugram");
        require(TelegramNoticeService.recordNotice(
                "k-mid", "yandex", "Яндекс Go", "Водитель ожидает", "У подъезда", 2000L,
                null, false),
                "record mid yandex");
        require(TelegramNoticeService.recordNotice(
                "k-new", "ayugram", "Команда", "Дима", "Деплой ок", 3000L,
                Arrays.asList(new TelegramNoticeService.NoticeMessage("Дима", "Деплой ок", 3000L)),
                true),
                "record newest ayugram");

        String json = TelegramNoticeService.noticesJson();
        int posNew = json.indexOf("\"chat\":\"Команда\"");
        int posMid = json.indexOf("\"app\":\"yandex\"");
        int posOld = json.indexOf("\"chat\":\"Алекс\"");
        require(posNew > 0 && posMid > posNew && posOld > posMid,
                "newest-first ordering in noticesJson: " + json);
        require(json.contains("\"count\":2") && json.contains("\"canReply\":true"),
                "count and canReply serialized: " + json);
        require(json.contains("\"sender\":\"Алекс\",\"text\":\"Как дела?\",\"timeMs\":900"),
                "full MessagingStyle array serialized: " + json);

        // Verify MAX_NOTICES = 24 eviction
        TelegramNoticeService.clear();
        for (int i = 1; i <= 28; i++) {
            require(TelegramNoticeService.recordNotice(
                    "bulk-" + i, "ayugram", "Chat " + i, "Sender " + i, "Body " + i, i * 10L,
                    null, false),
                    "bulk record " + i);
        }
        String bulkJson = TelegramNoticeService.noticesJson();
        require(!bulkJson.contains("\"Chat 4\"") && bulkJson.contains("\"Chat 5\"")
                && bulkJson.contains("\"Chat 28\""),
                "evicts oldest beyond MAX_NOTICES=24");
    }

    private static void mirrorLifecycleAndRemovalSync() {
        TelegramNoticeService.setActive(true);
        TelegramNoticeService.clear();

        final List<String> events = new ArrayList<String>();
        TelegramNoticeService.setDeliveryMirrorSinkForTest(new TelegramNoticeService.DeliveryMirrorSink() {
            @Override
            public boolean post(
                    Context context, String noticeId, String title, String body, PendingIntent contentIntent) {
                events.add("POST|" + noticeId + "|" + title + "|" + body);
                return true;
            }

            @Override
            public void cancel(Context context, String noticeId) {
                events.add("CANCEL|" + noticeId);
            }
        });
        try {
            // Self-package feedback loop guard
            require(!TelegramNoticeService.handlePosted(
                    null, "so.stencil.tern", "self-1", 0, StencilNotifications.DELIVERY_CHANNEL,
                    "", "Ozon · Доставка", "Курьер рядом", 100L, null, null, null, null),
                    "self package ignored to prevent feedback loop");
            require(events.isEmpty(), "self package never mirrors");

            // AyuGram group chat notification recorded without delivery mirror;
            // when EXTRA_TITLE equals EXTRA_CONVERSATION_TITLE, sender resolves to newest message sender.
            require(TelegramNoticeService.handlePosted(
                    null, "com.radolyn.ayugram", "tg-1", Notification.FLAG_AUTO_CANCEL, "messages",
                    "Дизайн", "Дизайн", "Готово", 200L,
                    Arrays.asList(new TelegramNoticeService.NoticeMessage("Алекс", "Готово", 200L)),
                    null, null, null),
                    "ayugram accepted");
            require(events.isEmpty(), "ayugram never posts delivery mirror");
            String tgJson = TelegramNoticeService.noticesJson();
            require(tgJson.contains("\"chat\":\"Дизайн\"") && tgJson.contains("\"sender\":\"Алекс\""),
                    "group chat resolves newest message sender: " + tgJson);

            // Yandex ongoing ride/courier tracking accepted & mirrored
            require(TelegramNoticeService.handlePosted(
                    null, "ru.yandex.taxi", "ya-1", Notification.FLAG_ONGOING_EVENT, "ride",
                    "", "Водитель ожидает", "Белый Kia Rio у подъезда", 300L, null, null, null, null),
                    "yandex ongoing delivery accepted");
            String yaId = TelegramNoticeService.sha256HexPrefix("ya-1");
            require(events.size() == 1
                    && events.get(0).equals("POST|" + yaId + "|Yandex Go · Курьер|Водитель ожидает — Белый Kia Rio у подъезда"),
                    "yandex mirror posted: " + events);

            // Ozon generic title doesn't duplicate "Ozon — ..." in mirror body
            require(TelegramNoticeService.handlePosted(
                    null, "ru.ozon.app.android", "oz-1", 0, "orders",
                    "", "Ozon", "Заказ передан курьеру, приедет через 15 мин", 400L,
                    null, null, null, null),
                    "ozon delivery accepted");
            String ozId = TelegramNoticeService.sha256HexPrefix("oz-1");
            require(events.size() == 2
                    && events.get(1).equals("POST|" + ozId + "|Ozon · Доставка|Заказ передан курьеру, приедет через 15 мин"),
                    "ozon mirror body avoids redundant app title: " + events);

            // Removal cancels exact mirror and removes notice from RAM
            long epBefore = TelegramNoticeService.epoch();
            require(TelegramNoticeService.handleRemoved(null, "ru.yandex.taxi", "ya-1"),
                    "handleRemoved removes yandex notice");
            require(TelegramNoticeService.epoch() == epBefore + 1, "removal bumps epoch");
            require(events.size() == 3 && events.get(2).equals("CANCEL|" + yaId),
                    "yandex mirror auto-canceled on removal: " + events);
            require(!TelegramNoticeService.noticesJson().contains(yaId),
                    "removed yandex notice absent from JSON");

            // Channel & tag constants contract
            require("tern_g2_delivery".equals(StencilNotifications.DELIVERY_CHANNEL),
                    "channel id matches contract");
            require("Tern · Доставка".equals(StencilNotifications.DELIVERY_CHANNEL_NAME),
                    "channel name matches contract");
            require(("g2_delivery:" + ozId).equals(StencilNotifications.deliveryMirrorTag(ozId)),
                    "stable delivery mirror tag");

            // Removing ayugram notice does not cancel delivery mirrors
            require(TelegramNoticeService.handleRemoved(null, "com.radolyn.ayugram", "tg-1"),
                    "handleRemoved removes ayugram notice");
            require(events.size() == 3, "ayugram removal does not touch delivery mirror");

            // Fail-closed replyToNotice / openDraft
            require(!TelegramNoticeService.replyToNotice(null, ozId, "спасибо"),
                    "replyToNotice fail-closed on null context");
            require(!TelegramNoticeService.openDraft(null, ozId, "черновик"),
                    "openDraft fail-closed on null context");
        } finally {
            TelegramNoticeService.setDeliveryMirrorSinkForTest(null);
            TelegramNoticeService.setActive(false);
        }
    }

    private static void migratePairedRelay() throws Exception {
        java.nio.file.Path dir = java.nio.file.Files.createTempDirectory("tern-relay-");
        java.io.File primary = dir.resolve("g2-widget-relay.json").toFile();
        java.io.File legacy = dir.resolve("legacy.json").toFile();
        try {
            java.nio.file.Files.write(legacy.toPath(),
                    "{\"url\":\"https://relay.example/push\",\"token\":\"test\"}".getBytes("UTF-8"));
            require(TelegramNoticeService.migrateRelayConfig(dir.toFile(), primary, legacy) != null,
                    "import paired relay");
            require(primary.exists() && !legacy.exists(), "consume external handoff");
            require("test".equals(TelegramNoticeService.migrateRelayConfig(dir.toFile(), primary, legacy).token),
                    "preserve private relay across restart");
        } finally {
            primary.delete();
            legacy.delete();
            java.nio.file.Files.delete(dir);
        }
    }

    public static void main(String[] args) throws Exception {
        migratePairedRelay();
        deliveryFilterRussianAndEnglish();
        messagingStyleAndJsonSchema();
        mirrorLifecycleAndRemovalSync();
    }
}
