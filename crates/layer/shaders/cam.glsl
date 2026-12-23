// Câmera reconstruída: movimento rígido do quadro anterior para o atual,
// P_atual = R·P_anterior + T, com a profundidade inversa w (depthfn.glsl) no
// lugar da distância: um ponto no pixel p com w projeta em
// π(R·raio(p) + T·w) (T na escala de 1/w; a escala absoluta não importa).
// Estado num buffer (escrito por camsolve.comp; zerado a cada quadro).
struct CamState {
    vec4 c0, c1, c2; // colunas de R
    vec4 tv;         // T.xyz; w: 1 = estimativa válida neste quadro
    vec4 st;         // x: fração de pontos que concordam; y: foco F (pixels); z: iterações
};

float camF;
vec2 camC;

void camSetup(CamState s, vec2 size) {
    camF = s.st.y;
    camC = 0.5 * size;
}

mat3 camR(CamState s) { return mat3(s.c0.xyz, s.c1.xyz, s.c2.xyz); }

// skew(v)·u = v × u
mat3 skew(vec3 v) { return mat3(0.0, v.z, -v.y, -v.z, 0.0, v.x, v.y, -v.x, 0.0); }

mat3 rodrigues(vec3 w) {
    float th = length(w);
    if (th < 1e-8) return mat3(1.0) + skew(w);
    mat3 k = skew(w / th);
    return mat3(1.0) + sin(th) * k + (1.0 - cos(th)) * (k * k);
}

vec3 rotLog(mat3 r) {
    float c = clamp((r[0][0] + r[1][1] + r[2][2] - 1.0) * 0.5, -1.0, 1.0);
    float th = acos(c);
    vec3 v = vec3(r[1][2] - r[2][1], r[2][0] - r[0][2], r[0][1] - r[1][0]);
    return th < 1e-6 ? 0.5 * v : th / (2.0 * sin(th)) * v;
}

vec3 ray(vec2 p) { return vec3((p - camC) / camF, 1.0); }

// Pixel p (prof. inversa w) do quadro fonte -> (pixel, prof. inversa) no
// destino, com o movimento (r, t). z <= 0 no retorno: atrás da câmera.
vec3 camFwd(mat3 r, vec3 t, vec2 p, float w) {
    vec3 q = r * ray(p) + t * w;
    if (q.z < 1e-4) return vec3(0.0, 0.0, -1.0);
    return vec3(q.xy / q.z * camF + camC, w / q.z);
}

// Pixel p do destino com prof. inversa w -> (pixel, prof. inversa) na fonte,
// para o movimento fonte -> destino (r, t).
vec3 camBwd(mat3 r, vec3 t, vec2 p, float w) {
    vec3 q = transpose(r) * (ray(p) - t * w);
    if (q.z < 1e-4) return vec3(0.0, 0.0, -1.0);
    return vec3(q.xy / q.z * camF + camC, w / q.z);
}

// Movimentos até o instante tau: anterior -> tau e atual -> tau.
void camPoses(CamState s, float tau, out mat3 ra, out vec3 ta, out mat3 rb, out vec3 tb) {
    mat3 r = camR(s);
    vec3 t = s.tv.xyz;
    ra = rodrigues(tau * rotLog(r));
    ta = tau * t;
    rb = ra * transpose(r);
    tb = ta - rb * t;
}
