public @interface MyAnno {}
class Example {
    @Override
    @PostMapping("/create")
    @RateLimiter(count = 120)
    @org.springframework.lang.Nullable
    @org.example.Policy(HTTP_200)
    public CommonResult<T> create(IPage<K> page, List<V> values) {
        var converter = ActivityConvert.INSTANCE;
        var limit = MAX_RETRY_COUNT + HTTP_200;
        var auth = "@ss.hasScope(...)";
        var text = """
            @PostMapping MAX_RETRY_COUNT
            """;
        char marker = '@';
        // @Override MAX_RETRY_COUNT
        return converter.convert(page);
    }
    /**
     * @param input @Override
     * @return MAX_RETRY_COUNT
     */
    void boundaries() {
        List<DTO> types;
        var ignored = A + _MAX + $MAX + MAX$RETRY + HTTP_200é + ÉMAX;
        var result = value.HTTP_200();
    }
}
