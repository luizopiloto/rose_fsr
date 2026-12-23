// Profundidade inversa (maior = mais perto), na posição p em pixels cheios.
// pc.j.y: 1 = profundidade invertida (1 perto, 0 longe).
float W(sampler2D z, vec2 p) {
    ivec2 s = textureSize(z, 0);
    float d = texelFetch(z, clamp(ivec2(p), ivec2(0), s - 1), 0).r;
    return pc.j.y != 0 ? d : 1.0 - d;
}
// Diferença relativa de profundidade inversa (~ diferença relativa de distância).
float rel(float a, float b) {
    return abs(a - b) / max(max(a, b), 1e-7);
}
